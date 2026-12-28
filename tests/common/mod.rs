#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub mod github;
pub mod idp;
use std::sync::atomic::{AtomicU32, Ordering};
use tycho::date::Day;
use tycho::store::Counts;

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("tycho-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn day(s: &str) -> Day {
    Day::parse(s).unwrap()
}

pub fn counts(days: &[(&str, i64)]) -> Counts {
    days.iter().map(|(d, n)| (day(d), *n)).collect()
}
