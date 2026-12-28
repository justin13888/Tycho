use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use tokio::signal::unix::SignalKind;
use tycho::collect::{Collector, initial_status};
use tycho::config::{Github, data_dir, oidc_from_env, var};
use tycho::date::{Day, now};
use tycho::oidc::Key;
use tycho::store::{Store, parse_pattern};
use tycho::web;

const USAGE: &str = "\
usage: tycho <command>

  serve                   collect daily and serve the web pages
  collect                 collect whatever is missing today, then exit
  track <pattern>...      start tracking owner/name or owner/*
  untrack <pattern>...    stop tracking; recorded data stays
  list                    show what is tracked
  keygen <file>           create the sign-in key; prints the public JWKS

Settings are environment variables; see the README.";

type Result = std::result::Result<ExitCode, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["serve"] => serve(),
        ["keygen", file] => keygen(file),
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

fn serve() -> Result {
    let oidc = oidc_from_env()?;
    if oidc.is_none() {
        eprintln!("warning: TYCHO_AUTH=none, anyone who can connect has full access");
    }
    let (store, _lock) = Store::open_writer(data_dir())?;
    let status = Arc::new(Mutex::new(initial_status(&store)));
    let (wake, woken) = std::sync::mpsc::sync_channel(1);
    let collector = Collector::new(store.clone(), Github::from_env()?, status.clone());
    let collecting = std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || collector.schedule(&woken))?;
    // The pages would look fine for days if this thread died: end instead,
    // and let Kubernetes start over.
    std::thread::spawn(move || {
        let _ = collecting.join();
        eprintln!("error: the collector stopped");
        std::process::exit(1);
    });

    let listen = var("TYCHO_LISTEN").unwrap_or_else(|| "0.0.0.0:8080".into());
    let metrics = var("TYCHO_METRICS_LISTEN").unwrap_or_else(|| "0.0.0.0:9090".into());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .thread_stack_size(512 * 1024)
        .build()?;
    runtime.block_on(async {
        let bind = async |address: &str| {
            let listener = tokio::net::TcpListener::bind(address).await;
            listener.map_err(|e| format!("cannot listen on {address}: {e}"))
        };
        let (pages, internal) = (bind(&listen).await?, bind(&metrics).await?);
        println!("listening on http://{listen}, metrics on http://{metrics}/metrics");
        let app = web::app(store, status.clone(), wake, oidc);
        let mut terminate = tokio::signal::unix::signal(SignalKind::terminate())?;
        // Every record is written whole or repaired at the next start, so
        // stopping at once is safe, even during a collection.
        tokio::select! {
            r = async { axum::serve(pages, web::router(app)).await } => r?,
            r = async { axum::serve(internal, web::internal_router(status)).await } => r?,
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        std::process::exit(0)
    })
}

fn keygen(file: &str) -> Result {
    let (pem, key) = Key::generate();
    // Never replaces an existing key, and only the owner may read it.
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| format!("cannot create {file}: {e}"))?;
    out.write_all(pem.as_bytes())?;
    eprintln!("wrote the private key to {file}; register this public JWKS with your server:");
    println!("{}", serde_json::to_string_pretty(&key.jwks())?);
    Ok(ExitCode::SUCCESS)
}

fn collect() -> Result {
    let (store, _lock) = Store::open_writer(data_dir())?;
    let status = Arc::new(Mutex::new(initial_status(&store)));
    let failures =
        Collector::new(store, Github::from_env()?, status).collect(Day::run_of(now()))?;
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
