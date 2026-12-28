//! Turns recorded observations into what the pages show.

use crate::date::Day;
use crate::store::{Observation, Store};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;

/// Removals can only be tied to the time between two observations.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Removed {
    pub from: i32,
    pub to: i32,
    pub lost: i64,
    /// Old stars that came back, for example when GitHub reinstates an account.
    pub returned: i64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Stars {
    /// Total after each day: surviving stars before tracking began, and the
    /// observed totals, dips included, from then on.
    pub total: Vec<(i32, i64)>,
    /// Stars given on each day. Before tracking began, only those that survived.
    pub gained: BTreeMap<i32, i64>,
    /// One entry per pair of neighbouring observations.
    pub removed: Vec<Removed>,
    /// Removed stars by the day they had been given.
    pub removed_by_origin: BTreeMap<i32, i64>,
    /// First and last run date of every stretch that was not collected.
    pub gaps: Vec<(i32, i32)>,
    pub first_run: Option<i32>,
    pub last_run: Option<i32>,
}

pub fn stars(observations: &[Observation]) -> Stars {
    let mut out = Stars::default();
    let Some((first, rest)) = observations.split_first() else {
        return out;
    };
    out.first_run = Some(first.run.0);
    let mut sum = 0;
    for &(day, n) in &first.changes {
        sum += n;
        out.gained.insert(day.0, n);
        if day < first.run {
            out.total.push((day.0, sum));
        }
    }
    out.total.push((first.run.0, first.total));
    let mut previous = first.run;
    for o in rest {
        let mut removed = Removed {
            from: previous.0,
            to: o.run.0 - 1,
            lost: 0,
            returned: 0,
        };
        for &(day, n) in &o.changes {
            if n < 0 {
                removed.lost -= n;
                *out.removed_by_origin.entry(day.0).or_insert(0) -= n;
            } else if day < previous {
                removed.returned += n;
            } else {
                *out.gained.entry(day.0).or_insert(0) += n;
            }
        }
        out.removed.push(removed);
        out.total.push((o.run.0, o.total));
        if o.run.0 > previous.0 + 1 {
            out.gaps.push((previous.0 + 1, o.run.0 - 1));
        }
        previous = o.run;
    }
    out.last_run = Some(previous.0);
    out
}

impl Stars {
    /// Gained and lost in the seven days before the last observation. Lost is
    /// unknown until there are two observations.
    pub fn week(&self) -> (i64, Option<i64>) {
        let Some(last) = self.last_run else {
            return (0, None);
        };
        let gained = self.gained.range(last - 7..last).map(|(_, n)| n).sum();
        let lost = self
            .removed
            .iter()
            .filter(|r| r.to >= last - 7)
            .map(|r| r.lost)
            .sum();
        (gained, (!self.removed.is_empty()).then_some(lost))
    }
}

/// A repository in the overview list.
#[derive(Clone, Debug)]
pub struct Summary {
    pub id: u64,
    pub name: String,
    pub stars: Option<i64>,
    pub gained: i64,
    pub lost: Option<i64>,
    pub last_run: Option<i32>,
    pub gaps: Vec<(i32, i32)>,
    pub problem: Option<String>,
}

pub fn summary(store: &Store, id: u64) -> Summary {
    let name = store.meta(id).ok().and_then(|mut m| m.remove("name"));
    let mut out = Summary {
        id,
        name: name.unwrap_or_else(|| format!("repository {id}")),
        stars: None,
        gained: 0,
        lost: None,
        last_run: None,
        gaps: Vec::new(),
        problem: None,
    };
    match store.stars(id) {
        Ok(observations) => {
            let series = stars(&observations);
            out.stars = observations.last().map(|o| o.total);
            (out.gained, out.lost) = series.week();
            out.last_run = series.last_run;
            out.gaps = series.gaps;
        }
        Err(e) => out.problem = Some(e.to_string()),
    }
    out
}

/// Value at the end of the radar axis. The scale is logarithmic, so half the
/// radius is roughly the square root of these numbers.
const RADAR: [(&str, f64); 5] = [
    ("Stars", 100_000.0),
    ("Contributors", 5_000.0),
    ("New stars / week", 1_000.0),
    ("Commits / week", 500.0),
    ("Forks", 20_000.0),
];

fn radar(values: [Option<i64>; 5]) -> Value {
    RADAR
        .iter()
        .zip(values)
        .map(|((name, full), value)| {
            let score = value.map(|v| {
                (100.0 * (v.max(0) as f64).ln_1p() / full.ln_1p())
                    .min(100.0)
                    .round() as i64
            });
            json!({"name": name, "value": value, "score": score, "full": full})
        })
        .collect()
}

/// Everything the page of one repository needs. Days are days since 1970.
pub fn detail(store: &Store, id: u64) -> io::Result<Option<Value>> {
    let observations = store.stars(id)?;
    let meta = store.meta(id)?;
    if observations.is_empty() && meta.is_empty() {
        return Ok(None);
    }
    let s = stars(&observations);
    let metrics = store.metrics(id)?;
    let releases = store.releases(id)?;

    // The newest record at least a week older than the last one.
    let last = metrics.last();
    let week_ago = last.and_then(|l| metrics.iter().rev().find(|m| m.run.0 <= l.run.0 - 7));
    let over_week = |name: &str| {
        let days = i64::from(last?.run.0 - week_ago?.run.0);
        Some((last?.get(name)? - week_ago?.get(name)?) * 7 / days)
    };
    let current = |name: &str| last.and_then(|l| l.get(name));
    let (gained, lost) = s.week();

    let mut series = serde_json::Map::new();
    for name in [
        "forks",
        "watchers",
        "issues_open",
        "prs_open",
        "commits",
        "contributors",
    ] {
        let points: Vec<(i32, i64)> = metrics
            .iter()
            .filter_map(|m| Some((m.run.0, m.get(name)?)))
            .collect();
        series.insert(name.into(), json!(points));
    }
    let mut newest = BTreeMap::new();
    let mut downloads: BTreeMap<i32, i64> = BTreeMap::new();
    let mut published = BTreeMap::new();
    for r in &releases {
        newest.insert(r.tag.as_str(), r.downloads);
        downloads.insert(r.run.0, newest.values().sum());
        if let Some(day) = r.published.get(..10).and_then(Day::parse) {
            published.insert(r.tag.as_str(), day.0);
        }
    }
    let mut traffic: BTreeMap<i32, [i64; 4]> = BTreeMap::new();
    for t in store.traffic(id)? {
        let row = traffic.entry(t.day.0).or_default();
        let at = if t.kind == "views" { 0 } else { 2 };
        (row[at], row[at + 1]) = (t.count, t.uniques);
    }
    let popular = store.popular(id)?;
    let top = |kind: &str| -> Vec<Value> {
        let last = popular.iter().rev().find(|p| p.kind == kind).map(|p| p.run);
        let rows = popular
            .iter()
            .filter(|p| p.kind == kind && Some(p.run) == last);
        rows.map(|p| json!([p.name, p.count, p.uniques])).collect()
    };

    Ok(Some(json!({
        "id": id,
        "meta": meta,
        "stars": s.total,
        "gained": s.gained.iter().collect::<Vec<_>>(),
        "removed": s.removed,
        "removed_by_origin": s.removed_by_origin.iter().collect::<Vec<_>>(),
        "gaps": s.gaps,
        "first_run": s.first_run,
        "last_run": s.last_run,
        "current": last.map(|m| crate::store::METRIC_NAMES.iter().zip(m.values).collect::<BTreeMap<_, _>>()),
        "week": {
            "gained": gained, "lost": lost,
            "commits": over_week("commits"),
            "issues_closed": over_week("issues_closed"),
            "prs_merged": over_week("prs_merged"),
        },
        "radar": radar([
            current("stars"), current("contributors"), Some(gained), over_week("commits"), current("forks"),
        ]),
        "series": series,
        "releases": published,
        "downloads": downloads.iter().collect::<Vec<_>>(),
        "traffic": traffic.iter().map(|(d, t)| (d, t[0], t[1], t[2], t[3])).collect::<Vec<_>>(),
        "referrers": top("referrer"),
        "paths": top("path"),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(run: i32, total: i64, changes: &[(i32, i64)]) -> Observation {
        let changes = changes.iter().map(|(d, n)| (Day(*d), *n)).collect();
        Observation {
            run: Day(run),
            time: 0,
            total,
            changes,
        }
    }

    #[test]
    fn separates_gained_lost_and_returned() {
        let s = stars(&[
            observation(100, 10, &[(50, 7), (99, 2), (100, 1)]),
            observation(101, 9, &[(50, -3), (100, 1), (101, 1)]),
            // 102 to 104 were missed.
            observation(105, 12, &[(50, 2), (101, -1), (103, 2)]),
        ]);
        assert_eq!(s.total, [(50, 7), (99, 9), (100, 10), (101, 9), (105, 12)]);
        assert_eq!(
            s.gained,
            [(50, 7), (99, 2), (100, 2), (101, 1), (103, 2)].into()
        );
        assert_eq!(
            s.removed,
            [
                Removed {
                    from: 100,
                    to: 100,
                    lost: 3,
                    returned: 0
                },
                Removed {
                    from: 101,
                    to: 104,
                    lost: 1,
                    returned: 2
                },
            ]
        );
        assert_eq!(s.removed_by_origin, [(50, 3), (101, 1)].into());
        assert_eq!(s.gaps, [(102, 104)]);
        // Every total equals the one before plus gained, minus lost.
        let gained: i64 = s.gained.values().sum();
        let net: i64 = s.removed.iter().map(|r| r.returned - r.lost).sum();
        assert_eq!(gained + net, 12);
        assert_eq!(s.week(), (7, Some(4)));
    }

    #[test]
    fn nothing_and_one_observation() {
        assert_eq!(stars(&[]), Stars::default());
        let s = stars(&[observation(100, 0, &[])]);
        assert_eq!(
            (s.total.as_slice(), s.week()),
            ([(100, 0)].as_slice(), (0, None))
        );
    }

    #[test]
    fn radar_is_bounded() {
        let r = radar([Some(1_000_000), Some(0), None, Some(-5), Some(141)]);
        let scores: Vec<_> = r
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["score"].as_i64())
            .collect();
        assert_eq!(scores, [Some(100), Some(0), None, Some(0), Some(50)]);
    }
}
