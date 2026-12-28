//! Kills a writing process again and again. This is a separate test program: a
//! process being started briefly shares open files, and with them the lock of
//! any other test running at that moment.

mod common;
use common::{TempDir, day};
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
