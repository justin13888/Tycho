//! Durability: reruns, interrupted writes, damage and concurrent writers.

mod common;
use common::{TempDir, counts, day};
use std::fs;
use std::process::{Command, Stdio};
use std::time::Duration;
use tycho::store::{Counts, Observation, Store, apply};

fn rebuild(observations: &[Observation]) -> Counts {
    let mut state = Counts::new();
    for o in observations {
        apply(&mut state, &o.changes);
    }
    state
}

#[test]
fn rebuilds_every_past_observation_and_ignores_reruns() {
    let dir = TempDir::new();
    let (store, _lock) = Store::open_writer(dir.path()).unwrap();
    let series = [
        counts(&[("2020-01-01", 5), ("2026-12-27", 2)]),
        counts(&[("2020-01-01", 4), ("2026-12-27", 9), ("2026-12-28", 1)]),
        counts(&[("2020-01-01", 4), ("2026-12-27", 9), ("2026-12-28", 1)]),
        counts(&[("2026-12-28", 1)]),
    ];
    for (n, state) in series.iter().enumerate() {
        let run = tycho::date::Day(day("2026-12-27").0 + n as i32);
        assert!(store.add_stars(1, run, 0, state).unwrap());
        assert!(!store.add_stars(1, run, 0, &series[0]).unwrap());
    }
    let observations = store.stars(1).unwrap();
    for (n, state) in series.iter().enumerate() {
        assert_eq!(&rebuild(&observations[..=n]), state);
    }
}

#[test]
fn recovers_from_a_cut_at_every_byte() {
    let dir = TempDir::new();
    let first = counts(&[("2020-01-01", 5), ("2026-12-27", 2)]);
    let second = counts(&[("2020-01-01", 4), ("2026-12-28", 7)]);
    let path = dir.path().join("repos/1/stars.tsv");
    {
        let (store, _lock) = Store::open_writer(dir.path()).unwrap();
        store.add_stars(1, day("2026-12-27"), 0, &first).unwrap();
        store.add_stars(1, day("2026-12-28"), 0, &second).unwrap();
    }
    let full = fs::read(&path).unwrap();
    for cut in 0..full.len() {
        fs::write(&path, &full[..cut]).unwrap();
        // A reader never sees the unfinished line, even before the repair.
        assert!(Store::new(dir.path()).stars(1).unwrap().len() < 2);
        let (store, _lock) = Store::open_writer(dir.path()).unwrap();
        store.add_stars(1, day("2026-12-27"), 0, &first).unwrap();
        store.add_stars(1, day("2026-12-28"), 0, &second).unwrap();
        assert_eq!(fs::read(&path).unwrap(), full, "cut at {cut}");
    }
    assert!(dir.path().join("recovered.log").exists());
}

#[test]
fn damage_is_reported_and_never_extended() {
    let dir = TempDir::new();
    let (store, _lock) = Store::open_writer(dir.path()).unwrap();
    store
        .add_stars(1, day("2026-12-27"), 0, &counts(&[("2020-01-01", 5)]))
        .unwrap();
    let path = dir.path().join("repos/1/stars.tsv");
    let damaged = fs::read_to_string(&path).unwrap().replace(":5", ":6");
    fs::write(&path, &damaged).unwrap();
    assert!(store.stars(1).is_err());
    assert!(
        store
            .add_stars(1, day("2026-12-28"), 0, &Counts::new())
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), damaged);
}

#[test]
fn refuses_a_second_writer() {
    let dir = TempDir::new();
    let first = Store::open_writer(dir.path()).unwrap();
    assert!(Store::open_writer(dir.path()).is_err());
    drop(first);
    assert!(Store::open_writer(dir.path()).is_ok());
}

#[test]
fn tracked_log_keeps_ids_until_removed() {
    let dir = TempDir::new();
    let store = Store::new(dir.path());
    assert!(store.track("a/b").unwrap());
    assert!(!store.track("a/b").unwrap());
    store.resolve("a/b", 7).unwrap();
    assert_eq!(store.tracked().unwrap().get("a/b"), Some(&Some(7)));
    assert!(store.untrack("a/b").unwrap());
    assert!(!store.untrack("a/b").unwrap());
    store.track("a/b").unwrap();
    assert_eq!(store.tracked().unwrap().get("a/b"), Some(&None));
}

/// Helper process for the kill test: appends observations until killed.
#[test]
#[ignore = "started by survives_being_killed"]
fn writer_process() {
    let (store, _lock) = Store::open_writer(std::env::var("TYCHO_TEST_DIR").unwrap()).unwrap();
    let done = store.stars(1).unwrap();
    let mut state = rebuild(&done);
    let mut run = done.last().map_or(day("2000-01-01"), |o| o.run);
    loop {
        run.0 += 1;
        state.insert(run, i64::from(run.0));
        assert!(store.add_stars(1, run, 0, &state).unwrap());
        println!("{run}");
    }
}

#[test]
fn survives_being_killed() {
    let dir = TempDir::new();
    for round in 0..12 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "writer_process", "--nocapture"])
            .env("TYCHO_TEST_DIR", dir.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(120 + round * 17));
        child.kill().unwrap();
        let output = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        let confirmed = output.lines().rev().find_map(tycho::date::Day::parse);
        let (store, _lock) = Store::open_writer(dir.path()).unwrap();
        let runs: Vec<i32> = store.stars(1).unwrap().iter().map(|o| o.run.0).collect();
        assert!(
            runs.windows(2).all(|w| w[1] == w[0] + 1),
            "gap or duplicate"
        );
        if let Some(confirmed) = confirmed {
            assert!(runs.last() >= Some(&confirmed.0), "lost a confirmed record");
        }
    }
    assert!(!Store::new(dir.path()).stars(1).unwrap().is_empty());
}
