//! The few GitHub API calls Tycho makes, with pacing and retries.

use crate::date::{DAY_SECS, Day, now, parse_time};
use crate::store::Counts;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufReader, Read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use ureq::config::RedirectAuthHeaders;
use ureq::http::Response;
use ureq::{Agent, Body};

const WEEKS_PER_PAGE: usize = 30;
const ATTEMPTS: u32 = 4;
/// Leave some of the hourly allowance for whatever else uses this token.
const RESERVE: i64 = 100;
const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct Error {
    pub status: Option<u16>,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "HTTP {status}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

fn error(message: impl Into<String>) -> Error {
    Error {
        status: None,
        message: message.into(),
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Limits GitHub reported with its last answer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Limits {
    pub remaining: Option<i64>,
    pub reset: Option<i64>,
    pub token_expires: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct Repo {
    pub id: u64,
    pub full_name: String,
    pub description: Option<String>,
    pub homepage: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    pub language: Option<String>,
    pub license: Option<License>,
    pub created_at: String,
    pub pushed_at: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub private: bool,
    pub forks_count: i64,
    #[serde(default)]
    pub subscribers_count: i64,
    pub size: i64,
    pub permissions: Option<Permissions>,
}

#[derive(Debug, Deserialize)]
pub struct License {
    pub spdx_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub admin: bool,
}

#[derive(Debug, Deserialize)]
struct Week {
    week: i64,
    total: i64,
    days: [i64; 7],
}

/// Totals only GraphQL offers.
#[derive(Debug, Default, PartialEq)]
pub struct Totals {
    pub stars: i64,
    pub issues_open: i64,
    pub issues_closed: i64,
    pub prs_open: i64,
    pub prs_closed: i64,
    pub prs_merged: i64,
    pub commits: Option<i64>,
    pub releases: i64,
}

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub published_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    pub download_count: i64,
}

#[derive(Debug, Deserialize)]
pub struct TrafficDay {
    pub timestamp: String,
    pub count: i64,
    pub uniques: i64,
}

#[derive(Debug, Deserialize)]
pub struct TopEntry {
    #[serde(alias = "referrer", alias = "path")]
    pub name: String,
    pub count: i64,
    pub uniques: i64,
}

pub struct Client {
    agent: Agent,
    base: String,
    token: Option<String>,
    limits: Mutex<Limits>,
    requests: AtomicU64,
    /// One second in production; tests use zero.
    unit: Duration,
}

/// One client per token: the main one, and those for single owners.
pub struct Clients {
    main: Client,
    owners: BTreeMap<String, Client>,
}

impl Clients {
    pub fn new(main: Client) -> Clients {
        Clients {
            main,
            owners: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, owner: &str, client: Client) {
        self.owners.insert(owner.to_lowercase(), client);
    }

    /// The client for `owner/name` or `owner/*`.
    pub fn of(&self, name: &str) -> &Client {
        let owner = name.split('/').next().unwrap_or_default().to_lowercase();
        self.owners.get(&owner).unwrap_or(&self.main)
    }

    /// The tightest allowance and the first expiry of all tokens.
    pub fn limits(&self) -> Limits {
        let all = || std::iter::once(&self.main).chain(self.owners.values());
        let tightest = all()
            .map(Client::limits)
            .filter(|l| l.remaining.is_some())
            .min_by_key(|l| l.remaining)
            .unwrap_or_default();
        Limits {
            token_expires: all().filter_map(|c| c.limits().token_expires).min(),
            ..tightest
        }
    }

    pub fn requests(&self) -> u64 {
        self.main.requests() + self.owners.values().map(Client::requests).sum::<u64>()
    }
}

fn header(response: &Response<Body>, name: &str) -> Option<String> {
    Some(response.headers().get(name)?.to_str().ok()?.to_string())
}

/// `page=` of the given relation in a `Link` header.
fn link_page(response: &Response<Body>, rel: &str) -> Option<i64> {
    let link = header(response, "link")?;
    let wanted = format!("rel=\"{rel}\"");
    let part = link.split(',').find(|p| p.contains(&wanted))?;
    let url = part.split_once('<')?.1.split_once('>')?.0;
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|p| p.strip_prefix("page="))?
        .parse()
        .ok()
}

fn body<T: DeserializeOwned>(response: &mut Response<Body>) -> Result<T> {
    let reader = response.body_mut().with_config().limit(MAX_BODY).reader();
    serde_json::from_reader(BufReader::new(reader))
        .map_err(|e| error(format!("unexpected answer from GitHub: {e}")))
}

impl Client {
    pub fn new(base: &str, token: Option<String>, unit: Duration) -> Client {
        let agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            // Renamed repositories redirect to their ID on the same host.
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .user_agent("tycho")
            .build()
            .into();
        Client {
            agent,
            base: base.trim_end_matches('/').to_string(),
            token,
            limits: Mutex::default(),
            requests: AtomicU64::new(0),
            unit,
        }
    }

    pub fn limits(&self) -> Limits {
        *self.limits.lock().unwrap()
    }

    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    fn sleep(&self, units: i64) {
        std::thread::sleep(self.unit * units.clamp(0, 3700) as u32);
    }

    fn note_limits(&self, response: &Response<Body>) {
        let number = |name| header(response, name)?.parse::<i64>().ok();
        let mut limits = self.limits.lock().unwrap();
        // GraphQL has its own allowance; Tycho barely touches it.
        if header(response, "x-ratelimit-resource").as_deref() != Some("graphql") {
            limits.remaining = number("x-ratelimit-remaining");
            limits.reset = number("x-ratelimit-reset");
        }
        if let Some(expires) = header(response, "github-authentication-token-expiration") {
            // "2027-01-24 00:14:28 UTC"; the zone is always UTC in practice.
            let time = expires
                .get(..19)
                .map(|t| format!("{}Z", t.replace(' ', "T")));
            limits.token_expires = time.and_then(|t| parse_time(&t));
        }
    }

    /// Sends one request, waiting and retrying where that can help.
    fn send(&self, path: &str, graphql: Option<&serde_json::Value>) -> Result<Response<Body>> {
        let url = format!("{}{path}", self.base);
        let auth = self.token.as_ref().map(|t| format!("Bearer {t}"));
        let mut attempt = 0;
        loop {
            attempt += 1;
            let limits = self.limits();
            if let (Some(remaining), Some(reset)) = (limits.remaining, limits.reset)
                && remaining < RESERVE
                && reset > now()
            {
                eprintln!("rate limit nearly used up, waiting until it resets");
                self.sleep(reset - now() + 1);
            }
            self.requests.fetch_add(1, Ordering::Relaxed);
            let result = match graphql {
                None => {
                    let mut request = self
                        .agent
                        .get(&url)
                        .header("accept", "application/vnd.github+json")
                        .header("x-github-api-version", "2022-11-28");
                    if let Some(auth) = &auth {
                        request = request.header("authorization", auth);
                    }
                    request.call()
                }
                Some(query) => {
                    let mut request = self.agent.post(&url);
                    if let Some(auth) = &auth {
                        request = request.header("authorization", auth);
                    }
                    request.send_json(query)
                }
            };
            let backoff = 2_i64.pow(attempt);
            let mut response = match result {
                Ok(response) => response,
                Err(_) if attempt < ATTEMPTS => {
                    self.sleep(backoff);
                    continue;
                }
                Err(e) => return Err(error(format!("cannot reach GitHub: {e}"))),
            };
            self.note_limits(&response);
            let status = response.status().as_u16();
            if (200..300).contains(&status) {
                return Ok(response);
            }
            let retry_after = header(&response, "retry-after").and_then(|v| v.parse().ok());
            let exhausted = header(&response, "x-ratelimit-remaining").as_deref() == Some("0");
            let limited = matches!(status, 403 | 429) && (retry_after.is_some() || exhausted);
            if attempt < ATTEMPTS && (limited || status == 429 || status >= 500) {
                let reset = header(&response, "x-ratelimit-reset")
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|_| exhausted)
                    .map(|reset| reset - now() + 1);
                self.sleep(retry_after.or(reset).unwrap_or(backoff));
                continue;
            }
            let mut text = String::new();
            let reader = response.body_mut().with_config().limit(4096).reader();
            let _ = reader.take(4096).read_to_string(&mut text);
            let message = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| Some(v.get("message")?.as_str()?.to_string()))
                .unwrap_or_else(|| "no explanation given".into());
            return Err(Error {
                status: Some(status),
                message,
            });
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        body(&mut self.send(path, None)?)
    }

    pub fn repo_by_name(&self, name: &str) -> Result<Repo> {
        self.get(&format!("/repos/{name}"))
    }

    pub fn repo(&self, id: u64) -> Result<Repo> {
        self.get(&format!("/repositories/{id}"))
    }

    /// Public repositories of a user or organisation that are not forks.
    pub fn repos_of(&self, owner: &str) -> Result<Vec<u64>> {
        let mut ids = Vec::new();
        for page in 1.. {
            let path = format!("/users/{owner}/repos?type=owner&per_page=100&page={page}");
            let mut response = self.send(&path, None)?;
            let more = link_page(&response, "next").is_some();
            let repos: Vec<Repo> = body(&mut response)?;
            ids.extend(repos.iter().filter(|r| !r.fork && !r.private).map(|r| r.id));
            if !more {
                break;
            }
        }
        Ok(ids)
    }

    /// Surviving stars per day since the repository was created.
    fn history(&self, id: u64) -> Result<Counts> {
        let mut counts = Counts::new();
        let mut previous: Option<i64> = None;
        for page in 1.. {
            let path = format!(
                "/repositories/{id}/stargazers/history?per_page={WEEKS_PER_PAGE}&page={page}"
            );
            let mut response = self.send(&path, None)?;
            let more = link_page(&response, "next").is_some();
            let weeks: Vec<Week> = body(&mut response)?;
            for w in &weeks {
                let expected = previous.is_none_or(|p| w.week == p - 7 * DAY_SECS);
                if !expected
                    || w.week % DAY_SECS != 0
                    || w.days.iter().any(|n| *n < 0)
                    || w.days.iter().sum::<i64>() != w.total
                {
                    return Err(error("star history is inconsistent between pages"));
                }
                previous = Some(w.week);
                let sunday = Day::of(w.week);
                for (n, stars) in w.days.iter().enumerate().filter(|(_, n)| **n > 0) {
                    counts.insert(Day(sunday.0 + n as i32), *stars);
                }
            }
            if !more {
                break;
            }
        }
        Ok(counts)
    }

    /// Star history that agrees with the live count, plus the other totals.
    /// GitHub sometimes answers with partial data; storing that would look
    /// like thousands of people removing their stars.
    pub fn stars_and_totals(&self, id: u64, name: &str) -> Result<(Counts, Totals)> {
        let mut problem = error("");
        for attempt in 0..3 {
            if attempt > 0 {
                self.sleep(20);
            }
            let before = self.totals(name)?.stars;
            let counts = match self.history(id) {
                Ok(counts) => counts,
                Err(e) if e.status.is_none() => {
                    problem = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let totals = self.totals(name)?;
            let sum: i64 = counts.values().sum();
            let (low, high) = (before.min(totals.stars), before.max(totals.stars));
            let slack = 1 + high / 1000;
            if (low - slack..=high + slack).contains(&sum) {
                return Ok((counts, totals));
            }
            problem = error(format!(
                "star history adds up to {sum}, but the repository has {} stars; not recorded",
                totals.stars
            ));
        }
        Err(problem)
    }

    pub fn totals(&self, name: &str) -> Result<Totals> {
        const QUERY: &str = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){\
            stargazerCount issuesOpen:issues(states:OPEN){totalCount} \
            issuesClosed:issues(states:CLOSED){totalCount} \
            prsOpen:pullRequests(states:OPEN){totalCount} \
            prsClosed:pullRequests(states:CLOSED){totalCount} \
            prsMerged:pullRequests(states:MERGED){totalCount} \
            releases{totalCount} \
            defaultBranchRef{target{... on Commit{history{totalCount}}}}}}";
        let (owner, repo) = name
            .split_once('/')
            .ok_or_else(|| error("bad repository name"))?;
        let query =
            serde_json::json!({"query": QUERY, "variables": {"owner": owner, "name": repo}});
        let mut response = self.send("/graphql", Some(&query))?;
        let answer: serde_json::Value = body(&mut response)?;
        let r = &answer["data"]["repository"];
        let count = |key: &str| r[key]["totalCount"].as_i64();
        let totals = || {
            Some(Totals {
                stars: r["stargazerCount"].as_i64()?,
                issues_open: count("issuesOpen")?,
                issues_closed: count("issuesClosed")?,
                prs_open: count("prsOpen")?,
                prs_closed: count("prsClosed")?,
                prs_merged: count("prsMerged")?,
                commits: r["defaultBranchRef"]["target"]["history"]["totalCount"].as_i64(),
                releases: count("releases")?,
            })
        };
        totals().ok_or_else(|| {
            let detail = answer["errors"][0]["message"].as_str();
            error(format!(
                "GraphQL: {}",
                detail.unwrap_or("incomplete answer")
            ))
        })
    }

    /// `None` where GitHub refuses to count (very large repositories).
    pub fn contributors(&self, id: u64) -> Result<Option<i64>> {
        let path = format!("/repositories/{id}/contributors?per_page=1&anon=1");
        let mut response = match self.send(&path, None) {
            Err(e) if e.status == Some(403) && e.message.contains("too large") => return Ok(None),
            other => other?,
        };
        if response.status().as_u16() == 204 {
            return Ok(Some(0));
        }
        if let Some(last) = link_page(&response, "last") {
            return Ok(Some(last));
        }
        let list: Vec<serde::de::IgnoredAny> = body(&mut response)?;
        Ok(Some(list.len() as i64))
    }

    pub fn releases(&self, id: u64) -> Result<Vec<Release>> {
        let all: Vec<Release> = self.get(&format!("/repositories/{id}/releases?per_page=100"))?;
        Ok(all.into_iter().filter(|r| !r.draft).collect())
    }

    /// `kind` is `views` or `clones`.
    pub fn traffic(&self, id: u64, kind: &str) -> Result<Vec<TrafficDay>> {
        let mut answer: BTreeMap<String, serde_json::Value> =
            self.get(&format!("/repositories/{id}/traffic/{kind}"))?;
        serde_json::from_value(answer.remove(kind).unwrap_or_default())
            .map_err(|e| error(format!("unexpected answer from GitHub: {e}")))
    }

    /// `kind` is `referrers` or `paths`.
    pub fn popular(&self, id: u64, kind: &str) -> Result<Vec<TopEntry>> {
        self.get(&format!("/repositories/{id}/traffic/popular/{kind}"))
    }
}
