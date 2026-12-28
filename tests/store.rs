//! Durability: reruns, interrupted writes, damage and concurrent writers.

mod common;
use common::{TempDir, counts, day};
use std::fs;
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
