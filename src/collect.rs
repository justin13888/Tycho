//! The daily collection and its schedule.

use crate::config::Github;
use crate::date::{DAY_SECS, Day, RUN_HOUR_SECS, now, parse_time};
use crate::github::{Client, Clients, Error, Limits};
use crate::series::{Summary, summary};
use crate::store::{Metrics, Popular, Release, Store, Traffic};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the web pages and metrics show about the collector.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub running: bool,
    pub limits: Limits,
    /// End of the last collection without failures.
    pub last_success: Option<i64>,
    pub last_finished: Option<i64>,
    /// Tracked entries that failed in the most recent collection.
    pub failing: usize,
    pub tracked: BTreeSet<u64>,
    /// Every repository with data, kept here so pages need not read all files.
    pub repos: BTreeMap<u64, Summary>,
}

pub type SharedStatus = Arc<Mutex<Status>>;

pub struct Collector {
    pub store: Store,
    pub github: Github,
    pub status: SharedStatus,
    run: Day,
    done: BTreeSet<u64>,
}

impl Collector {
    pub fn new(store: Store, github: Github, status: SharedStatus) -> Collector {
        Collector {
            store,
            github,
            status,
            run: Day(i32::MIN),
            done: BTreeSet::new(),
        }
    }

    /// Repositories already finished in this run date, so that a restart does
    /// not repeat work. Metrics are written last, after any failure is logged.
    fn load_done(&mut self, run: Day) -> io::Result<()> {
        self.run = run;
        self.done.clear();
        let log = self.store.recent_runs()?;
        let failed: BTreeSet<u64> = log
            .iter()
            .filter(|l| l.run == run && l.kind == "fail")
            .filter_map(|l| l.id)
            .collect();
        for id in self.store.repo_ids()? {
            let collected = |s: &Store| Some(s.metrics(id).ok()?.last()?.run >= run);
            if !failed.contains(&id) && collected(&self.store) == Some(true) {
                self.done.insert(id);
            }
        }
        Ok(())
    }

    /// Collects everything still missing for a run date. Returns the number
    /// of failures; each one is also in `runs.tsv`.
    pub fn collect(&mut self, run: Day) -> io::Result<usize> {
        if self.run != run {
            self.load_done(run)?;
        }
        let started = now();
        self.status.lock().unwrap().running = true;
        let result = self.collect_inner(run, started);
        let mut status = self.status.lock().unwrap();
        status.running = false;
        status.last_finished = Some(now());
        match &result {
            Ok(0) => {
                status.failing = 0;
                status.last_success = Some(now());
            }
            Ok(n) => status.failing = *n,
            Err(_) => status.failing = status.failing.max(1),
        }
        result
    }

    fn collect_inner(&mut self, run: Day, started: i64) -> io::Result<usize> {
        let (clients, problems) = match self.github.clients() {
            Ok(clients) => clients,
            Err(e) => {
                self.fail(run, None, "token", &e.to_string())?;
                return Ok(1);
            }
        };
        let mut failures = problems.len();
        for problem in &problems {
            self.fail(run, None, "token", problem)?;
        }
        let targets = self.targets(&clients, run, &mut failures)?;
        let ids: BTreeSet<u64> = targets.keys().copied().collect();
        {
            // If a lookup failed, keep what is already known to be tracked.
            let mut status = self.status.lock().unwrap();
            if failures == problems.len() {
                status.tracked.clear();
            }
            status.tracked.extend(&ids);
        }
        let pending: Vec<u64> = ids.difference(&self.done).copied().collect();
        for id in &pending {
            let failed = self.collect_repo(&clients, &targets[id], run, *id)?;
            if failed {
                failures += 1;
            } else {
                self.done.insert(*id);
            }
            let summary = summary(&self.store, *id);
            let mut status = self.status.lock().unwrap();
            status.limits = clients.limits();
            status.repos.insert(*id, summary);
        }
        if !pending.is_empty() || failures > 0 {
            let detail = format!(
                "collected={} failed={failures} requests={} seconds={}",
                pending.len(),
                clients.requests(),
                now() - started
            );
            println!("run {run}: {detail}");
            self.store.log(run, "run", None, &detail)?;
        }
        Ok(failures)
    }

    fn fail(&self, run: Day, id: Option<u64>, what: &str, why: &str) -> io::Result<()> {
        eprintln!(
            "failed: {} {what}: {why}",
            id.map_or("-".into(), |i| i.to_string())
        );
        self.store.log(run, "fail", id, &format!("{what}: {why}"))
    }

    /// The repositories to collect, each with the entry that names its owner.
    fn targets(
        &self,
        clients: &Clients,
        run: Day,
        failures: &mut usize,
    ) -> io::Result<BTreeMap<u64, String>> {
        let mut ids = BTreeMap::new();
        for (pattern, known) in self.store.tracked()? {
            let c = clients.of(&pattern);
            let found = match (known, pattern.strip_suffix("/*")) {
                (Some(id), _) => Ok(vec![id]),
                (None, Some(owner)) => c.repos_of(owner),
                (None, None) => c.repo_by_name(&pattern).map(|r| vec![r.id]),
            };
            match found {
                Ok(found) => {
                    if known.is_none() && !pattern.ends_with("/*") {
                        self.store.resolve(&pattern, found[0])?;
                    }
                    ids.extend(found.into_iter().map(|id| (id, pattern.clone())));
                }
                Err(e) => {
                    *failures += 1;
                    self.fail(run, None, &pattern, &e.to_string())?;
                }
            }
        }
        Ok(ids)
    }

    /// Returns whether anything failed. A failure of one part does not keep
    /// the others from being recorded. Storage errors end the run.
    fn collect_repo(&self, clients: &Clients, entry: &str, run: Day, id: u64) -> io::Result<bool> {
        let mut failed = false;
        let mut note = |what: &str, e: &Error| {
            failed = true;
            self.fail(run, Some(id), what, &e.to_string())
        };

        let repo = match clients.of(entry).repo(id) {
            Ok(repo) => repo,
            Err(e) => {
                note("repository", &e)?;
                return Ok(true);
            }
        };
        // It may have moved to another owner since it was added.
        let c = clients.of(&repo.full_name);
        let totals = match c.stars_and_totals(id, &repo.full_name) {
            Ok((counts, totals)) => {
                match self.store.add_stars(id, run, now(), &counts) {
                    Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                        // A damaged file must not stop the other repositories.
                        note(
                            "star file",
                            &Error {
                                status: None,
                                message: e.to_string(),
                            },
                        )?;
                    }
                    other => {
                        other?;
                    }
                }
                Some(totals)
            }
            Err(e) => {
                note("star history", &e)?;
                c.totals(&repo.full_name).ok()
            }
        };

        let text = |v: &Option<String>| v.clone().unwrap_or_default();
        let license = repo.license.as_ref().and_then(|l| l.spdx_id.clone());
        let visibility = if repo.private { "private" } else { "public" };
        self.store.update_meta(
            id,
            run,
            &[
                ("name", repo.full_name.clone()),
                ("description", text(&repo.description)),
                ("homepage", text(&repo.homepage)),
                ("topics", repo.topics.join(" ")),
                ("language", text(&repo.language)),
                ("license", license.unwrap_or_default()),
                ("created", repo.created_at.clone()),
                ("archived", repo.archived.to_string()),
                ("visibility", visibility.into()),
            ],
        )?;

        match c.releases(id) {
            Ok(list) => {
                let list: Vec<Release> = list
                    .into_iter()
                    .map(|r| Release {
                        run,
                        downloads: r.assets.iter().map(|a| a.download_count).sum(),
                        published: r.published_at.unwrap_or_default(),
                        tag: r.tag_name,
                    })
                    .collect();
                self.store.update_releases(id, &list)?;
            }
            Err(e) => note("releases", &e)?,
        }
        let contributors = match c.contributors(id) {
            Ok(n) => n,
            Err(e) => {
                note("contributors", &e)?;
                None
            }
        };
        if self.github.traffic
            && repo.permissions.as_ref().is_some_and(|p| p.admin)
            && let Err(e) = self.collect_traffic(c, run, id)?
        {
            let owner = repo.full_name.split('/').next().unwrap_or_default();
            let hint = match e.status {
                Some(403) => {
                    format!(
                        "traffic (needs a token owned by {owner} with \"Administration: read\")"
                    )
                }
                _ => "traffic".into(),
            };
            note(&hint, &e)?;
        }

        // Without the GraphQL totals the record is left out, and retried.
        if let Some(t) = totals {
            self.store.add_metrics(
                id,
                &Metrics {
                    run,
                    time: now(),
                    values: [
                        Some(t.stars),
                        Some(repo.forks_count),
                        Some(repo.subscribers_count),
                        Some(t.issues_open),
                        Some(t.issues_closed),
                        Some(t.prs_open),
                        Some(t.prs_closed),
                        Some(t.prs_merged),
                        t.commits,
                        contributors,
                        Some(t.releases),
                        Some(repo.size),
                    ],
                    pushed_at: text(&repo.pushed_at),
                },
            )?;
        }
        Ok(failed)
    }

    fn collect_traffic(&self, c: &Client, run: Day, id: u64) -> io::Result<Result<(), Error>> {
        let today = Day::of(now());
        let mut days = Vec::new();
        for kind in ["views", "clones"] {
            let list = match c.traffic(id, kind) {
                Ok(list) => list,
                Err(e) => return Ok(Err(e)),
            };
            days.extend(list.into_iter().filter_map(|t| {
                let day = Day::of(parse_time(&t.timestamp)?);
                // Today is still counting.
                (day < today).then(|| Traffic {
                    run,
                    day,
                    kind: kind.into(),
                    count: t.count,
                    uniques: t.uniques,
                })
            }));
        }
        self.store.update_traffic(id, &days)?;
        let last = self.store.popular(id)?.last().map(|p| p.run);
        if last.is_some_and(|last| last != run && run.0 - last.0 < 7) {
            return Ok(Ok(()));
        }
        for (kind, endpoint) in [("referrer", "referrers"), ("path", "paths")] {
            let list = match c.popular(id, endpoint) {
                Ok(list) => list,
                Err(e) => return Ok(Err(e)),
            };
            let list: Vec<Popular> = list
                .into_iter()
                .map(|e| Popular {
                    run,
                    kind: kind.into(),
                    name: e.name,
                    count: e.count,
                    uniques: e.uniques,
                })
                .collect();
            self.store.add_popular(id, kind, &list)?;
        }
        Ok(Ok(()))
    }

    /// Runs forever: once per run date, again after failures with growing
    /// pauses, and at once when `wake` receives a message.
    pub fn schedule(mut self, wake: &Receiver<()>) {
        let (mut current, mut retry_at, mut pause) = (Day(i32::MIN), None, 1);
        let mut woken = false;
        loop {
            let run = Day::run_of(now());
            if run != current {
                pause = 1;
            }
            if run != current || woken || retry_at.is_some_and(|t| now() >= t) {
                current = run;
                let failures = self.collect(run).unwrap_or_else(|e| {
                    eprintln!("cannot store data: {e}");
                    1
                });
                retry_at = (failures > 0).then(|| now() + pause * 3600);
                pause = (pause * 2).min(8);
            }
            // Look at the clock at least every ten minutes: it may be changed.
            let next_run = (i64::from(Day::run_of(now()).0) + 1) * DAY_SECS + RUN_HOUR_SECS;
            let next = retry_at.map_or(next_run, |t| next_run.min(t));
            let wait = (next - now()).clamp(1, 600) as u64;
            woken = match wake.recv_timeout(Duration::from_secs(wait)) {
                Ok(()) => {
                    while wake.try_recv().is_ok() {}
                    true
                }
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return,
            };
        }
    }
}

/// Status after a restart, from the log.
pub fn initial_status(store: &Store) -> Status {
    let runs = store.recent_runs().unwrap_or_default();
    let finished: Vec<_> = runs.iter().filter(|l| l.kind == "run").collect();
    let clean = |l: &&&crate::store::RunLine| l.detail.contains(" failed=0 ");
    let ids = store.repo_ids().unwrap_or_default();
    let tracked = store.tracked().unwrap_or_default();
    Status {
        repos: ids.into_iter().map(|id| (id, summary(store, id))).collect(),
        tracked: tracked.into_values().flatten().collect(),
        last_success: finished.iter().rev().find(clean).map(|l| l.time),
        last_finished: finished.last().map(|l| l.time),
        ..Status::default()
    }
}
