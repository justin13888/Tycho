//! Collection against a fake GitHub, including the ways the real one fails.

mod common;
use common::github::{FakeGithub, answer};
use common::{TempDir, day};
use serde_json::json;
use tycho::collect::{Collector, SharedStatus};
use tycho::date::Day;
use tycho::store::{Store, WriterLock};

struct Setup {
    dir: TempDir,
    github: FakeGithub,
    store: Store,
    collector: Collector,
    _lock: WriterLock,
}

fn setup() -> Setup {
    let dir = TempDir::new();
    let github = FakeGithub::start("2026-12-23");
    github.add(
        7,
        "a/b",
        "2020-01-01",
        &["2020-01-05", "2020-01-05", "2025-01-14", "2026-12-23"],
    );
    let (store, lock) = Store::open_writer(dir.path()).unwrap();
    store.track("a/b").unwrap();
    let collector = Collector::new(store.clone(), github.config(), SharedStatus::default());
    Setup {
        dir,
        github,
        store,
        collector,
        _lock: lock,
    }
}

impl Setup {
    fn run(&mut self, date: &str) -> usize {
        self.github.today(date);
        self.collector.collect(day(date)).unwrap()
    }

    fn changes(&self, id: u64) -> Vec<Vec<(String, i64)>> {
        let observations = self.store.stars(id).unwrap();
        let text = |c: &(Day, i64)| (c.0.to_string(), c.1);
        observations
            .iter()
            .map(|o| o.changes.iter().map(text).collect())
            .collect()
    }

    fn failures(&self) -> Vec<String> {
        let runs = self.store.recent_runs().unwrap();
        runs.into_iter()
            .filter(|l| l.kind == "fail")
            .map(|l| l.detail)
            .collect()
    }

    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let repo = self.dir.path().join("repos/7");
        let mut files: Vec<_> = std::fs::read_dir(repo)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| {
                (
                    e.file_name().into_string().unwrap(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }
}

fn change(day: &str, n: i64) -> (String, i64) {
    (day.into(), n)
}

#[test]
fn sees_stars_unstars_and_restars_across_missed_days() {
    let mut s = setup();
    assert_eq!(s.run("2026-12-23"), 0);

    // Someone from 2020 leaves, two people arrive.
    s.github.unstar(7, "2020-01-05");
    s.github.star(7, "2026-12-23");
    s.github.star(7, "2026-12-24");
    assert_eq!(s.run("2026-12-24"), 0);

    // Three missed days across a week boundary; the 2025 star is renewed.
    s.github.unstar(7, "2025-01-14");
    s.github.star(7, "2026-12-26");
    s.github.star(7, "2026-12-28");
    assert_eq!(s.run("2026-12-28"), 0);
    assert_eq!(s.run("2026-12-29"), 0);

    assert_eq!(
        s.changes(7),
        [
            vec![
                change("2020-01-05", 2),
                change("2025-01-14", 1),
                change("2026-12-23", 1)
            ],
            vec![
                change("2020-01-05", -1),
                change("2026-12-23", 1),
                change("2026-12-24", 1)
            ],
            vec![
                change("2025-01-14", -1),
                change("2026-12-26", 1),
                change("2026-12-28", 1)
            ],
            vec![],
        ]
    );
    let metrics = s.store.metrics(7).unwrap();
    assert_eq!(metrics.len(), 4);
    assert_eq!(metrics[3].get("contributors"), Some(42));
    assert_eq!(metrics[3].get("commits"), Some(99));
    assert_eq!(s.store.meta(7).unwrap()["description"], "tabs\tand\nlines");
}

#[test]
fn reruns_and_restarts_add_nothing() {
    let mut s = setup();
    s.github.repo(7, |r| r.admin = true);
    assert_eq!(s.run("2026-12-23"), 0);
    let before = s.files();
    assert!(before.iter().any(|(name, _)| name == "traffic.tsv"));
    s.github.star(7, "2026-12-23");
    let requests = s.github.world.lock().unwrap().requests.len();
    assert_eq!(s.run("2026-12-23"), 0);
    // A restarted process knows from the files that nothing is left to do.
    s.collector = Collector::new(s.store.clone(), s.github.config(), SharedStatus::default());
    assert_eq!(s.run("2026-12-23"), 0);
    assert_eq!(s.files(), before);
    assert_eq!(s.github.world.lock().unwrap().requests.len(), requests);
}

#[test]
fn partial_star_data_is_never_recorded() {
    let mut s = setup();
    assert_eq!(s.run("2026-12-23"), 0);
    s.github.fault(|path, _| {
        path.ends_with("/history")
            .then(|| answer(200, None, &json!([])))
    });
    assert_eq!(s.run("2026-12-24"), 1);
    assert_eq!(s.changes(7).len(), 1);
    assert!(
        s.failures()[0].contains("adds up to 0"),
        "{:?}",
        s.failures()
    );
    // The other data was still kept, and the retry fills in the stars.
    assert_eq!(s.store.metrics(7).unwrap().len(), 2);
    s.github.heal();
    assert_eq!(s.run("2026-12-24"), 0);
    assert_eq!(s.changes(7).len(), 2);
    assert_eq!(s.store.metrics(7).unwrap().len(), 2);
}

#[test]
fn a_week_starting_mid_fetch_is_fetched_again() {
    let mut s = setup();
    s.github.today("2026-12-26");
    let mut calls = 0;
    s.github.fault(move |path, world| {
        if path.ends_with("/history") {
            calls += 1;
            if calls == 2 {
                world.today = Some(day("2026-12-27"));
            }
        }
        None
    });
    assert_eq!(s.collector.collect(day("2026-12-27")).unwrap(), 0);
    assert_eq!(s.store.stars(7).unwrap()[0].total, 4);
}

#[test]
fn garbled_answers_and_outages_are_reported_then_recovered() {
    let mut s = setup();
    for (status, body) in [(502, json!("<html>")), (200, json!({"week": "x"}))] {
        s.github.fault(move |path, _| {
            path.ends_with("/history")
                .then(|| answer(status, None, &body))
        });
        assert_eq!(s.run("2026-12-23"), 1);
        assert!(s.store.stars(7).unwrap().is_empty());
    }
    s.github.heal();
    assert_eq!(s.run("2026-12-23"), 0);
    assert_eq!(s.store.stars(7).unwrap().len(), 1);
}

#[test]
fn short_failures_and_rate_limits_are_retried_silently() {
    let mut s = setup();
    let mut n = 0;
    s.github.fault(move |_, _| {
        n += 1;
        match n % 3 {
            1 => Some(answer(500, None, &json!({}))),
            2 => Some(answer(429, None, &json!({}))),
            _ => None,
        }
    });
    assert_eq!(s.run("2026-12-23"), 0);
}

#[test]
fn renames_are_followed_and_a_reused_name_is_not() {
    let mut s = setup();
    assert_eq!(s.run("2026-12-23"), 0);
    s.github.repo(7, |r| r.name = "new/name".into());
    s.github.add(8, "a/b", "2026-12-01", &[]);
    assert_eq!(s.run("2026-12-24"), 0);
    assert_eq!(s.store.repo_ids().unwrap(), [7]);
    assert_eq!(s.store.meta(7).unwrap()["name"], "new/name");
}

#[test]
fn one_broken_repository_does_not_stop_the_others() {
    let mut s = setup();
    s.github.add(9, "c/d", "2026-12-01", &["2026-12-02"]);
    s.store.track("c/d").unwrap();
    s.store.track("gone/gone").unwrap();
    assert_eq!(s.run("2026-12-23"), 1);
    s.github.world.lock().unwrap().repos.remove(&7);
    assert_eq!(s.run("2026-12-24"), 2);
    assert_eq!(s.store.stars(9).unwrap().len(), 2);
    assert_eq!(s.store.stars(7).unwrap().len(), 1);
    // A retry only repeats what failed.
    let before = s.store.recent_runs().unwrap().len();
    assert_eq!(s.run("2026-12-24"), 2);
    assert_eq!(s.store.recent_runs().unwrap().len(), before + 3);
}

#[test]
fn owner_wildcard_skips_forks() {
    let mut s = setup();
    s.github.add(1, "me/one", "2026-12-01", &[]);
    s.github.add(2, "me/two", "2026-12-01", &[]);
    s.github.add(3, "me/fork", "2026-12-01", &[]);
    s.github.repo(3, |r| r.fork = true);
    s.store.untrack("a/b").unwrap();
    s.store.track("me/*").unwrap();
    assert_eq!(s.run("2026-12-23"), 0);
    assert_eq!(s.store.repo_ids().unwrap(), [1, 2]);
}

#[test]
fn traffic_needs_permission_and_keeps_finished_days_only() {
    let mut s = setup();
    s.github.repo(7, |r| r.admin = true);
    s.github.fault(|path, _| {
        let denied = json!({"message": "Resource not accessible by personal access token"});
        path.contains("/traffic/")
            .then(|| answer(403, None, &denied))
    });
    assert_eq!(s.run("2026-12-23"), 1);
    assert!(s.failures()[0].contains("Administration: read"));
    assert_eq!(s.store.stars(7).unwrap().len(), 1);
    s.collector.github.traffic = false;
    assert_eq!(s.run("2026-12-23"), 0, "no complaints once turned off");
    s.collector.github.traffic = true;
    s.github.heal();
    assert_eq!(s.run("2026-12-24"), 0);
    let traffic = s.store.traffic(7).unwrap();
    assert_eq!(traffic.len(), 26);
    assert!(traffic.iter().all(|t| t.day < Day::of(tycho::date::now())));
    assert_eq!(s.store.popular(7).unwrap().len(), 2);
    assert_eq!(s.run("2026-12-25"), 0);
    assert_eq!(s.store.popular(7).unwrap().len(), 2, "weekly, not daily");
}

#[test]
fn an_owner_with_its_own_token_gets_only_that_one() {
    let mut s = setup();
    s.github.add(8, "Org/x", "2026-12-01", &[]);
    s.github.add(9, "org/y", "2026-12-01", &[]);
    for id in 7..=9 {
        s.github.repo(id, |r| r.admin = true);
    }
    s.store.track("Org/x").unwrap();
    s.store.track("org/*").unwrap();
    // Like GitHub: traffic only with a token of the repository's owner.
    s.github.fault(|path, world| {
        let owned_by_org = [
            "/repositories/8",
            "/repositories/9",
            "/repos/Org",
            "/users/org",
        ]
        .iter()
        .any(|p| path.starts_with(p));
        let right = if owned_by_org { "org-token" } else { "test" };
        let denied = json!({"message": "Resource not accessible by personal access token"});
        (path != "/graphql" && world.token != right).then(|| answer(403, None, &denied))
    });
    let file = s.dir.path().join("org-token");
    let files = &mut s.collector.github.owner_token_files;
    files.insert("org".into(), file.clone());

    // A missing file is reported and does not stop the others.
    assert!(s.run("2026-12-23") > 0);
    assert!(s.failures()[0].contains("token: org: cannot read"));
    assert_eq!(s.store.traffic(7).unwrap().len(), 26);

    std::fs::write(&file, "org-token\n").unwrap();
    assert_eq!(s.run("2026-12-24"), 0);
    for id in 7..=9 {
        assert_eq!(s.store.traffic(id).unwrap().len(), 26, "{id}");
    }
}

#[test]
fn download_counts_refresh_weekly_and_new_releases_at_once() {
    let mut s = setup();
    for (n, date) in ["2026-12-23", "2026-12-24", "2026-12-29", "2026-12-30"]
        .iter()
        .enumerate()
    {
        s.github.repo(7, |r| {
            r.releases[0].1 += 1;
            if n == 2 {
                r.releases.push(("v2".into(), 0));
            }
        });
        assert_eq!(s.run(date), 0);
    }
    let releases = s.store.releases(7).unwrap();
    let rows: Vec<_> = releases
        .iter()
        .map(|r| (r.run.to_string(), r.tag.as_str(), r.downloads))
        .collect();
    let row = |run: &str, tag, n| (run.to_string(), tag, n);
    assert_eq!(
        rows,
        [
            row("2026-12-23", "v1", 11),
            row("2026-12-29", "v2", 0),
            row("2026-12-30", "v1", 14)
        ]
    );
}
