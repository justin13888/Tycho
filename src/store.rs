//! Append-only text files. The format is described in docs/FORMAT.md.

use crate::date::{Day, format_time, now, parse_time};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const FORMAT: &str = include_str!("../docs/FORMAT.md");

const TRACKED: (&str, &str) = ("tracked.tsv", "time\taction\tpattern\tgithub_id");
const RUNS: (&str, &str) = ("runs.tsv", "time\trun_date\tkind\tgithub_id\tdetail");
const STARS: (&str, &str) = ("stars.tsv", "run_date\ttime\ttotal\tchanges");
const METRICS: (&str, &str) = (
    "metrics.tsv",
    "run_date\ttime\tstars\tforks\twatchers\tissues_open\tissues_closed\tprs_open\tprs_closed\tprs_merged\tcommits\tcontributors\treleases\tsize_kb\tpushed_at",
);
const META: (&str, &str) = ("meta.tsv", "run_date\tfield\tvalue");
const RELEASES: (&str, &str) = ("releases.tsv", "run_date\ttag\tpublished_at\tdownloads");
const TRAFFIC: (&str, &str) = ("traffic.tsv", "run_date\tday\tkind\tcount\tuniques");
const POPULAR: (&str, &str) = ("popular.tsv", "run_date\tkind\tname\tcount\tuniques");

/// Stars that still exist, by the day they were given. Never holds zeros.
pub type Counts = BTreeMap<Day, i64>;

#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub run: Day,
    pub time: i64,
    pub total: i64,
    pub changes: Vec<(Day, i64)>,
}

pub const METRIC_NAMES: [&str; 12] = [
    "stars",
    "forks",
    "watchers",
    "issues_open",
    "issues_closed",
    "prs_open",
    "prs_closed",
    "prs_merged",
    "commits",
    "contributors",
    "releases",
    "size_kb",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    pub run: Day,
    pub time: i64,
    /// In the order of `METRIC_NAMES`.
    pub values: [Option<i64>; 12],
    pub pushed_at: String,
}

impl Metrics {
    pub fn get(&self, name: &str) -> Option<i64> {
        self.values[METRIC_NAMES.iter().position(|n| *n == name)?]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub run: Day,
    pub tag: String,
    pub published: String,
    pub downloads: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Traffic {
    pub run: Day,
    pub day: Day,
    pub kind: String,
    pub count: i64,
    pub uniques: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Popular {
    pub run: Day,
    pub kind: String,
    pub name: String,
    pub count: i64,
    pub uniques: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunLine {
    pub time: i64,
    pub run: Day,
    pub kind: String,
    pub id: Option<u64>,
    pub detail: String,
}

/// Held for as long as a process may write observations.
#[derive(Debug)]
pub struct WriterLock(#[allow(dead_code)] File);

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (c, c == '\\') {
            (_, true) => match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => {}
            },
            _ => out.push(c),
        }
    }
    out
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn encode_changes(changes: &[(Day, i64)]) -> String {
    let mut out = String::new();
    let mut next: Option<Day> = None;
    for &(day, delta) in changes {
        // Up to four unchanged days are cheaper as ",0" than as a new item.
        match next {
            Some(n) if day >= n && day.0 - n.0 <= 4 => {
                for _ in n.0..day.0 {
                    out.push_str(",0");
                }
                out.push(',');
            }
            _ => {
                if next.is_some() {
                    out.push(' ');
                }
                out.push_str(&day.compact());
                out.push(':');
            }
        }
        out.push_str(&delta.to_string());
        next = Some(Day(day.0 + 1));
    }
    out
}

fn decode_changes(s: &str) -> Option<Vec<(Day, i64)>> {
    let mut out = Vec::new();
    for item in s.split(' ').filter(|i| !i.is_empty()) {
        let (start, deltas) = item.split_once(':')?;
        let start = Day::parse(start)?;
        for (n, delta) in deltas.split(',').enumerate() {
            let delta: i64 = delta.parse().ok()?;
            if delta != 0 {
                out.push((Day(start.0 + n as i32), delta));
            }
        }
    }
    Some(out)
}

pub fn apply(counts: &mut Counts, changes: &[(Day, i64)]) {
    for &(day, delta) in changes {
        let value = counts.entry(day).or_insert(0);
        *value += delta;
        if *value == 0 {
            counts.remove(&day);
        }
    }
}

fn difference(old: &Counts, new: &Counts) -> Vec<(Day, i64)> {
    let mut all: BTreeMap<Day, i64> = new.clone();
    for (day, value) in old {
        *all.entry(*day).or_insert(0) -= value;
    }
    all.into_iter().filter(|(_, delta)| *delta != 0).collect()
}

/// Moves an unfinished last line to `recovered.log`.
fn recover(root: &Path, path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    // Search backwards for the last newline without loading the whole file.
    let (mut end, mut keep) = (len, 0);
    while end > 0 {
        let start = end.saturating_sub(4096);
        let mut block = vec![0; (end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut block)?;
        if let Some(i) = block.iter().rposition(|b| *b == b'\n') {
            keep = start + i as u64 + 1;
            break;
        }
        end = start;
    }
    if keep == len {
        return Ok(());
    }
    let mut tail = Vec::new();
    file.seek(SeekFrom::Start(keep))?;
    file.read_to_end(&mut tail)?;
    let name = path.strip_prefix(root).unwrap_or(path).display();
    let line = format!(
        "{}\t{name}\t{}\n",
        format_time(now()),
        escape(&String::from_utf8_lossy(&tail))
    );
    let log_path = root.join("recovered.log");
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    log.write_all(line.as_bytes())?;
    log.sync_all()?;
    sync_dir(root)?;
    file.set_len(keep)?;
    file.sync_all()?;
    eprintln!("recovered: moved an unfinished line of {name} to recovered.log");
    Ok(())
}

impl Store {
    /// Opens the directory for reading and for `track`/`untrack`.
    pub fn new(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    /// Opens the directory for collection: takes the lock and repairs files.
    pub fn open_writer(root: impl Into<PathBuf>) -> io::Result<(Store, WriterLock)> {
        let store = Store::new(root);
        fs::create_dir_all(store.root.join("repos"))?;
        let lock = File::create(store.root.join(".lock"))?;
        lock.try_lock().map_err(|e| {
            io::Error::other(format!(
                "{} is in use by another Tycho process ({e})",
                store.root.display()
            ))
        })?;
        let mut dirs = vec![store.root.clone()];
        for entry in fs::read_dir(store.root.join("repos"))? {
            dirs.push(entry?.path());
        }
        for dir in dirs.iter().filter(|d| d.is_dir()) {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().is_some_and(|e| e == "tsv") {
                    recover(&store.root, &path)?;
                }
            }
        }
        let format = store.root.join("FORMAT.md");
        if fs::read_to_string(&format).ok().as_deref() != Some(FORMAT) {
            let tmp = store.root.join("FORMAT.md.tmp");
            let mut file = File::create(&tmp)?;
            file.write_all(FORMAT.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &format)?;
        }
        sync_dir(&store.root)?;
        Ok((store, WriterLock(lock)))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn repo_path(&self, id: u64, file: &str) -> PathBuf {
        self.root.join("repos").join(id.to_string()).join(file)
    }

    /// Every repository that has data, tracked or not.
    pub fn repo_ids(&self) -> io::Result<Vec<u64>> {
        let mut ids = Vec::new();
        match fs::read_dir(self.root.join("repos")) {
            Ok(entries) => {
                for entry in entries {
                    ids.extend(
                        entry?
                            .file_name()
                            .to_str()
                            .and_then(|n| n.parse::<u64>().ok()),
                    );
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Appends whole lines, or leaves the file as it was.
    fn append(&self, path: &Path, header: &str, lines: &str) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let dir = path.parent().unwrap_or(&self.root);
        if !dir.exists() {
            fs::create_dir_all(dir)?;
            sync_dir(dir.parent().unwrap_or(&self.root))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        let len = file.metadata()?.len();
        let text = if len == 0 {
            format!("# {header}\n{lines}")
        } else {
            let mut last = [0];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                return Err(invalid(format!(
                    "{} ends in an unfinished line; restart Tycho to repair it",
                    path.display()
                )));
            }
            lines.to_string()
        };
        let written = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(e) = written {
            // For example a full disk: take back the partial line.
            let _ = file.set_len(len).and_then(|()| file.sync_all());
            return Err(e);
        }
        if len == 0 {
            sync_dir(dir)?;
        }
        Ok(())
    }

    /// Parses every complete line. A line that does not parse is an error: it
    /// means damage, and quietly skipping it would falsify the history.
    fn read<T>(&self, path: &Path, parse: impl Fn(&[&str]) -> Option<T>) -> io::Result<Vec<T>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        };
        let complete = &text[..text.rfind('\n').map_or(0, |i| i + 1)];
        let mut out = Vec::new();
        for (n, line) in complete.lines().enumerate() {
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            match parse(&fields) {
                Some(value) => out.push(value),
                None => {
                    return Err(invalid(format!(
                        "{}:{}: damaged line",
                        path.display(),
                        n + 1
                    )));
                }
            }
        }
        Ok(out)
    }

    pub fn stars(&self, id: u64) -> io::Result<Vec<Observation>> {
        let path = self.repo_path(id, STARS.0);
        let observations = self.read(&path, |f| {
            Some(Observation {
                run: Day::parse(f.first()?)?,
                time: parse_time(f.get(1)?)?,
                total: f.get(2)?.parse().ok()?,
                changes: decode_changes(f.get(3)?)?,
            })
        })?;
        let (mut sum, mut last) = (0, None);
        for o in &observations {
            sum += o.changes.iter().map(|(_, delta)| delta).sum::<i64>();
            if sum != o.total || last >= Some(o.run) {
                return Err(invalid(format!(
                    "{}: record {} does not add up",
                    path.display(),
                    o.run
                )));
            }
            last = Some(o.run);
        }
        Ok(observations)
    }

    /// Records one observation. Returns false if this run date already has one.
    pub fn add_stars(&self, id: u64, run: Day, time: i64, new: &Counts) -> io::Result<bool> {
        let mut old = Counts::new();
        for o in self.stars(id)? {
            if o.run >= run {
                return Ok(false);
            }
            apply(&mut old, &o.changes);
        }
        let line = format!(
            "{run}\t{}\t{}\t{}\n",
            format_time(time),
            new.values().sum::<i64>(),
            encode_changes(&difference(&old, new))
        );
        self.append(&self.repo_path(id, STARS.0), STARS.1, &line)?;
        Ok(true)
    }

    pub fn metrics(&self, id: u64) -> io::Result<Vec<Metrics>> {
        self.read(&self.repo_path(id, METRICS.0), |f| {
            let mut values = [None; 12];
            for (i, value) in values.iter_mut().enumerate() {
                *value = match *f.get(i + 2)? {
                    "-" => None,
                    n => Some(n.parse().ok()?),
                };
            }
            Some(Metrics {
                run: Day::parse(f.first()?)?,
                time: parse_time(f.get(1)?)?,
                values,
                pushed_at: (*f.get(14)?).into(),
            })
        })
    }

    pub fn add_metrics(&self, id: u64, m: &Metrics) -> io::Result<bool> {
        if self
            .metrics(id)?
            .last()
            .is_some_and(|last| last.run >= m.run)
        {
            return Ok(false);
        }
        let values = m
            .values
            .map(|v| v.map_or("-".into(), |n| n.to_string()))
            .join("\t");
        let line = format!(
            "{}\t{}\t{values}\t{}\n",
            m.run,
            format_time(m.time),
            escape(&m.pushed_at)
        );
        self.append(&self.repo_path(id, METRICS.0), METRICS.1, &line)?;
        Ok(true)
    }

    /// The newest value of every descriptive field.
    pub fn meta(&self, id: u64) -> io::Result<BTreeMap<String, String>> {
        let rows = self.read(&self.repo_path(id, META.0), |f| {
            Day::parse(f.first()?)?;
            Some(((*f.get(1)?).to_string(), unescape(f.get(2)?)))
        })?;
        Ok(rows.into_iter().collect())
    }

    pub fn update_meta(&self, id: u64, run: Day, fields: &[(&str, String)]) -> io::Result<()> {
        let old = self.meta(id)?;
        let lines: String = fields
            .iter()
            .filter(|(k, v)| old.get(*k) != Some(v))
            .map(|(k, v)| format!("{run}\t{k}\t{}\n", escape(v)))
            .collect();
        self.append(&self.repo_path(id, META.0), META.1, &lines)
    }

    /// All release records, oldest first.
    pub fn releases(&self, id: u64) -> io::Result<Vec<Release>> {
        self.read(&self.repo_path(id, RELEASES.0), |f| {
            Some(Release {
                run: Day::parse(f.first()?)?,
                tag: unescape(f.get(1)?),
                published: (*f.get(2)?).into(),
                downloads: f.get(3)?.parse().ok()?,
            })
        })
    }

    pub fn update_releases(&self, id: u64, now: &[Release]) -> io::Result<()> {
        let rows = self.releases(id)?;
        // The newest record per tag. Counts are refreshed weekly per release.
        let known: BTreeMap<&str, &Release> = rows.iter().map(|r| (r.tag.as_str(), r)).collect();
        let lines: String = now
            .iter()
            .filter(|r| match known.get(r.tag.as_str()) {
                None => true,
                Some(old) => old.downloads != r.downloads && r.run.0 - old.run.0 >= 7,
            })
            .map(|r| {
                let (tag, published) = (escape(&r.tag), escape(&r.published));
                format!("{}\t{tag}\t{published}\t{}\n", r.run, r.downloads)
            })
            .collect();
        self.append(&self.repo_path(id, RELEASES.0), RELEASES.1, &lines)
    }

    /// The newest numbers for every day and kind, by day.
    pub fn traffic(&self, id: u64) -> io::Result<Vec<Traffic>> {
        let rows = self.read(&self.repo_path(id, TRAFFIC.0), |f| {
            Some(Traffic {
                run: Day::parse(f.first()?)?,
                day: Day::parse(f.get(1)?)?,
                kind: (*f.get(2)?).into(),
                count: f.get(3)?.parse().ok()?,
                uniques: f.get(4)?.parse().ok()?,
            })
        })?;
        let newest: BTreeMap<(Day, String), Traffic> = rows
            .into_iter()
            .map(|t| ((t.day, t.kind.clone()), t))
            .collect();
        Ok(newest.into_values().collect())
    }

    pub fn update_traffic(&self, id: u64, now: &[Traffic]) -> io::Result<()> {
        let old = self.traffic(id)?;
        let lines: String = now
            .iter()
            .filter(|t| {
                !old.iter().any(|o| {
                    (o.day, &o.kind, o.count, o.uniques) == (t.day, &t.kind, t.count, t.uniques)
                })
            })
            .map(|t| {
                let Traffic {
                    run,
                    day,
                    kind,
                    count,
                    uniques,
                } = t;
                format!("{run}\t{day}\t{kind}\t{count}\t{uniques}\n")
            })
            .collect();
        self.append(&self.repo_path(id, TRAFFIC.0), TRAFFIC.1, &lines)
    }

    pub fn popular(&self, id: u64) -> io::Result<Vec<Popular>> {
        self.read(&self.repo_path(id, POPULAR.0), |f| {
            Some(Popular {
                run: Day::parse(f.first()?)?,
                kind: (*f.get(1)?).into(),
                name: unescape(f.get(2)?),
                count: f.get(3)?.parse().ok()?,
                uniques: f.get(4)?.parse().ok()?,
            })
        })
    }

    /// Records one kind (`referrer` or `path`) at most once per run date.
    pub fn add_popular(&self, id: u64, kind: &str, now: &[Popular]) -> io::Result<()> {
        let old = self.popular(id)?;
        let lines: String = now
            .iter()
            .filter(|p| {
                !old.iter()
                    .any(|o| o.run == p.run && o.kind == kind && o.name == p.name)
            })
            .map(|p| {
                let name = escape(&p.name);
                format!("{}\t{kind}\t{name}\t{}\t{}\n", p.run, p.count, p.uniques)
            })
            .collect();
        self.append(&self.repo_path(id, POPULAR.0), POPULAR.1, &lines)
    }

    /// Patterns to collect, with the GitHub ID where already known.
    pub fn tracked(&self) -> io::Result<BTreeMap<String, Option<u64>>> {
        let rows = self.read(&self.root.join(TRACKED.0), |f| {
            parse_time(f.first()?)?;
            Some((
                (*f.get(1)?).to_string(),
                (*f.get(2)?).to_string(),
                f.get(3)?.parse::<u64>().ok(),
            ))
        })?;
        let mut active = BTreeMap::new();
        for (action, pattern, id) in rows {
            match action.as_str() {
                "add" => {
                    active.entry(pattern).or_insert(None);
                }
                "resolve" => {
                    active.entry(pattern).and_modify(|known| *known = id);
                }
                "remove" => {
                    active.remove(&pattern);
                }
                other => return Err(invalid(format!("tracked.tsv: unknown action {other}"))),
            }
        }
        Ok(active)
    }

    fn log_tracked(&self, action: &str, pattern: &str, id: Option<u64>) -> io::Result<()> {
        let id = id.map_or("-".into(), |i| i.to_string());
        let line = format!("{}\t{action}\t{pattern}\t{id}\n", format_time(now()));
        self.append(&self.root.join(TRACKED.0), TRACKED.1, &line)
    }

    /// Returns false if the pattern was already tracked.
    pub fn track(&self, pattern: &str) -> io::Result<bool> {
        let new = !self.tracked()?.contains_key(pattern);
        if new {
            self.log_tracked("add", pattern, None)?;
        }
        Ok(new)
    }

    pub fn untrack(&self, pattern: &str) -> io::Result<bool> {
        let known = self.tracked()?.contains_key(pattern);
        if known {
            self.log_tracked("remove", pattern, None)?;
        }
        Ok(known)
    }

    pub fn resolve(&self, pattern: &str, id: u64) -> io::Result<()> {
        self.log_tracked("resolve", pattern, Some(id))
    }

    pub fn log(&self, run: Day, kind: &str, id: Option<u64>, detail: &str) -> io::Result<()> {
        let id = id.map_or("-".into(), |i| i.to_string());
        let line = format!(
            "{}\t{run}\t{kind}\t{id}\t{}\n",
            format_time(now()),
            escape(detail)
        );
        self.append(&self.root.join(RUNS.0), RUNS.1, &line)
    }

    /// The newest log lines, oldest first, reading at most the last 128 KiB.
    pub fn recent_runs(&self) -> io::Result<Vec<RunLine>> {
        let mut file = match File::open(self.root.join(RUNS.0)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let start = file.metadata()?.len().saturating_sub(128 * 1024);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        let lines = text.lines().skip(usize::from(start > 0));
        let parse = |line: &str| {
            let f: Vec<&str> = line.split('\t').collect();
            Some(RunLine {
                time: parse_time(f.first()?)?,
                run: Day::parse(f.get(1)?)?,
                kind: (*f.get(2)?).into(),
                id: f.get(3)?.parse().ok(),
                detail: unescape(f.get(4)?),
            })
        };
        Ok(lines.filter_map(parse).collect())
    }
}

/// Checks and normalises `owner/name` or `owner/*`. Also accepts a GitHub URL.
pub fn parse_pattern(input: &str) -> Option<String> {
    let s = input.trim();
    let s = s.strip_prefix("https://github.com/").unwrap_or(s);
    let s = s.trim_end_matches('/').trim_end_matches(".git");
    let (owner, name) = s.split_once('/')?;
    let owner_ok = (1..=39).contains(&owner.len())
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    let name_ok = name == "*"
        || ((1..=100).contains(&name.len())
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')));
    (owner_ok && name_ok).then(|| s.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Day {
        Day::parse(s).unwrap()
    }

    #[test]
    fn changes_round_trip_and_bridge_short_gaps() {
        let changes = vec![
            (d("20250114"), -1),
            (d("20261220"), 5),
            (d("20261225"), 2),
            (d("20261231"), 1),
        ];
        let text = encode_changes(&changes);
        assert_eq!(text, "20250114:-1 20261220:5,0,0,0,0,2 20261231:1");
        assert_eq!(decode_changes(&text), Some(changes));
        assert_eq!(decode_changes(""), Some(vec![]));
        for bad in ["20250114", "20250114:", "2025:1", "20250114:1,x"] {
            assert_eq!(decode_changes(bad), None, "{bad}");
        }
    }

    #[test]
    fn escaping_round_trips() {
        let s = "tab\there\\n literal\r\nnew \\ end";
        assert_eq!(unescape(&escape(s)), s);
        assert!(!escape(s).contains(['\t', '\n', '\r']));
    }

    #[test]
    fn patterns() {
        for (input, want) in [
            ("PyTorch/pytorch", Some("pytorch/pytorch")),
            ("https://github.com/a/b.git", Some("a/b")),
            (" justin13888/* ", Some("justin13888/*")),
            ("a/..", None),
            ("a/b/c", None),
            ("a", None),
            ("a/b\tc", None),
            ("*/*", None),
        ] {
            assert_eq!(parse_pattern(input).as_deref(), want, "{input}");
        }
    }
}
