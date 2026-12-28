//! Fills a directory with invented repositories, to try the pages or to
//! measure size and memory: `cargo run --example simulate -- <dir> <repos> <days>`
//!
//! The first repository is as large as the biggest on GitHub, the rest vary.

use tycho::date::{Day, RUN_HOUR_SECS, now};
use tycho::store::{Counts, Metrics, Release, Store, Traffic};

/// A small deterministic random number generator (xorshift).
struct Random(u64);

impl Random {
    fn below(&mut self, n: i64) -> i64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as i64 % n.max(1)
    }
}

fn simulate(store: &Store, id: u64, days: i32) -> std::io::Result<()> {
    let mut random = Random(id.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let last = Day::run_of(now());
    let first = Day(last.0 - days + 1);
    let age = if id == 1 {
        3650
    } else {
        200 + random.below(2500) as i32
    };
    let pace = if id == 1 {
        30
    } else {
        [0, 0, 1, 3, 12][random.below(5) as usize]
    };
    let born = Day(first.0 - age);
    let gained = |random: &mut Random| {
        let spike = if random.below(150) == 0 { pace * 20 } else { 0 };
        let quiet = i64::from(random.below(12) == 0);
        random.below(pace * 2 + 1) + spike + quiet
    };
    let mut counts: Counts = (born.0..first.0)
        .map(|d| (Day(d), gained(&mut random)))
        .collect();
    counts.retain(|_, n| *n > 0);
    store.update_meta(
        id,
        first,
        &[
            ("name", format!("example/repository-{id}")),
            (
                "description",
                "An invented repository with invented numbers".into(),
            ),
            ("topics", "example simulated".into()),
            ("language", "Rust".into()),
            ("license", "MIT".into()),
            ("created", format!("{born}T00:00:00Z")),
        ],
    )?;
    let mut commits = 1000;
    for run in (first.0..=last.0).map(Day) {
        let n = gained(&mut random);
        if n > 0 {
            counts.insert(run, n);
        }
        // Some people leave every day, and now and then GitHub clears out.
        let total: i64 = counts.values().sum();
        let purge = if random.below(120) == 0 {
            total / 200
        } else {
            0
        };
        for _ in 0..random.below(pace / 2 + 1) + purge {
            let from = random.below(i64::from(run.0 - born.0)) as i32 + born.0;
            let found = counts.range(Day(from)..).next().map(|(d, _)| *d);
            if let Some(n) = found.and_then(|d| counts.get_mut(&d)) {
                *n -= 1;
            }
            counts.retain(|_, n| *n > 0);
        }
        if (150..153).contains(&(run.0 - first.0)) {
            continue; // an outage
        }
        let time = i64::from(run.0) * 86_400 + RUN_HOUR_SECS + 4;
        store.add_stars(id, run, time, &counts)?;
        commits += random.below(20);
        let total = counts.values().sum::<i64>();
        let step = i64::from(run.0 - first.0);
        let values = [
            total,
            total / 4,
            total / 50,
            40 + step % 30,
            900 + step,
            12 + step % 7,
            60,
            800 + step,
            commits,
            40 + step / 9,
            5 + step / 45,
            20_000,
        ];
        let pushed_at = format!("{run}T08:00:00Z");
        store.add_metrics(
            id,
            &Metrics {
                run,
                time,
                values: values.map(Some),
                pushed_at,
            },
        )?;
        let releases: Vec<Release> = (0..=step / 45)
            .map(|n| Release {
                run,
                tag: format!("v1.{n}"),
                published: format!("{}T00:00:00Z", Day(first.0 + n as i32 * 45)),
                downloads: (step - n * 45) * 37,
            })
            .collect();
        store.update_releases(id, &releases)?;
        if id % 2 == 1 {
            let day = Day(run.0 - 1);
            let traffic = ["views", "clones"].map(|kind| {
                let count = 20 + random.below(60);
                Traffic {
                    run,
                    day,
                    kind: kind.into(),
                    count,
                    uniques: count / 3,
                }
            });
            store.update_traffic(id, &traffic)?;
        }
    }
    store.track(&format!("example/repository-{id}"))?;
    store.resolve(&format!("example/repository-{id}"), id)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, repos, days] = &args[..] else {
        return Err("usage: simulate <dir> <repos> <days>".into());
    };
    let (repos, days): (u64, i32) = (repos.parse()?, days.parse()?);
    let (store, _lock) = Store::open_writer(dir)?;
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let store = &store;
                scope.spawn(move || {
                    (1..=repos)
                        .filter(|id| id % 4 == worker)
                        .try_for_each(|id| simulate(store, id, days))
                })
            })
            .collect();
        workers.into_iter().try_for_each(|w| w.join().unwrap())
    })?;
    store.log(
        Day::run_of(now()),
        "run",
        None,
        "collected=0 failed=0 requests=0 seconds=0",
    )?;
    Ok(())
}
