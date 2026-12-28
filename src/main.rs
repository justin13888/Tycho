use std::process::ExitCode;
use tycho::collect::{Collector, initial_status};
use tycho::config::{Github, data_dir};
use tycho::date::{Day, now};
use tycho::store::{Store, parse_pattern};

const USAGE: &str = "\
usage: tycho <command>

  collect                 collect whatever is missing today, then exit
  track <pattern>...      start tracking owner/name or owner/*
  untrack <pattern>...    stop tracking; recorded data stays
  list                    show what is tracked

Settings are environment variables; see the README.";

type Result = std::result::Result<ExitCode, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["collect"] => collect(),
        ["track", patterns @ ..] if !patterns.is_empty() => change(patterns, true),
        ["untrack", patterns @ ..] if !patterns.is_empty() => change(patterns, false),
        ["list"] => list(),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    result.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        ExitCode::FAILURE
    })
}

fn collect() -> Result {
    let (store, _lock) = Store::open_writer(data_dir())?;
    let status = std::sync::Arc::new(std::sync::Mutex::new(initial_status(&store)));
    let failures = Collector::new(store, Github::from_env(), status).collect(Day::run_of(now()))?;
    Ok(if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn change(patterns: &[&str], add: bool) -> Result {
    let store = Store::new(data_dir());
    for input in patterns {
        let pattern = parse_pattern(input)
            .ok_or_else(|| format!("{input:?} is neither owner/name nor owner/*"))?;
        let changed = if add {
            store.track(&pattern)?
        } else {
            store.untrack(&pattern)?
        };
        let what = match (add, changed) {
            (true, true) => "now tracked",
            (true, false) => "already tracked",
            (false, true) => "no longer tracked",
            (false, false) => "was not tracked",
        };
        println!("{pattern}: {what}");
    }
    Ok(ExitCode::SUCCESS)
}

fn list() -> Result {
    for (pattern, id) in Store::new(data_dir()).tracked()? {
        println!("{pattern}\t{}", id.map_or("-".into(), |i| i.to_string()));
    }
    Ok(ExitCode::SUCCESS)
}
