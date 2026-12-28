//! A fake GitHub that counts stars the way the real one does.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::Response;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tycho::config::Github;
use tycho::date::{DAY_SECS, Day};

#[derive(Clone, Debug)]
pub struct FakeRepo {
    pub name: String,
    pub created: Day,
    /// The day each surviving star was given.
    pub stars: Vec<Day>,
    pub admin: bool,
    pub fork: bool,
    pub releases: Vec<(String, i64)>,
}

#[derive(Debug, Default)]
pub struct World {
    pub today: Option<Day>,
    pub repos: BTreeMap<u64, FakeRepo>,
    /// Called before each answer; may change the world or replace the answer.
    pub fault: Option<Fault>,
    pub requests: Vec<String>,
    /// The token of the request being answered.
    pub token: String,
}

type FaultFn = Box<dyn FnMut(&str, &mut World) -> Option<Response<Body>> + Send>;
pub struct Fault(pub FaultFn);
impl std::fmt::Debug for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Fault")
    }
}

#[derive(Clone)]
pub struct FakeGithub {
    pub world: Arc<Mutex<World>>,
    pub url: String,
}

pub fn answer(status: u16, link: Option<String>, body: &Value) -> Response<Body> {
    let mut r = Response::builder()
        .status(status)
        .header("x-ratelimit-remaining", "4000")
        .header("x-ratelimit-reset", "1")
        .header(
            "github-authentication-token-expiration",
            "2027-01-24 00:14:28 UTC",
        );
    if let Some(link) = link {
        r = r.header("link", link);
    }
    r.body(Body::from(body.to_string())).unwrap()
}

fn repo_json(id: u64, r: &FakeRepo) -> Value {
    json!({
        "id": id, "full_name": r.name, "description": "tabs\tand\nlines", "homepage": null,
        "topics": ["a", "b"], "language": "Rust", "license": {"spdx_id": "MIT"},
        "created_at": format!("{}T00:00:00Z", r.created), "pushed_at": "2026-12-01T00:00:00Z",
        "fork": r.fork, "forks_count": 3, "subscribers_count": 2, "size": 10,
        "permissions": {"admin": r.admin},
    })
}

fn history(r: &FakeRepo, today: Day, page: i32) -> Response<Body> {
    let sunday = |d: Day| d.0 - (d.0 + 4).rem_euclid(7);
    let weeks = (sunday(today) - sunday(r.created)) / 7 + 1;
    let list: Vec<Value> = ((page - 1) * 30..(page * 30).min(weeks))
        .map(|w| {
            let start = sunday(today) - 7 * w;
            let count = |n| r.stars.iter().filter(|s| s.0 == start + n).count();
            let days: Vec<usize> = (0..7).map(count).collect();
            let total: usize = days.iter().sum();
            json!({"week": i64::from(start) * DAY_SECS, "total": total, "days": days})
        })
        .collect();
    let next = (page * 30 < weeks)
        .then(|| format!("<http://x/h?per_page=30&page={}>; rel=\"next\"", page + 1));
    answer(200, next, &json!(list))
}

async fn handle(State(world): State<Arc<Mutex<World>>>, request: Request) -> Response<Body> {
    let uri = request.uri().clone();
    let token = request
        .headers()
        .get("authorization")
        .map_or("", |v| v.to_str().unwrap().strip_prefix("Bearer ").unwrap());
    let token = token.to_string();
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap();
    let mut world = world.lock().unwrap();
    let path = uri.path().to_string();
    world.requests.push(uri.to_string());
    world.token = token;
    if let Some(mut fault) = world.fault.take() {
        let replaced = (fault.0)(&path, &mut world);
        world.fault = Some(fault);
        if let Some(response) = replaced {
            return response;
        }
    }
    let page = uri
        .query()
        .and_then(|q| {
            q.split('&')
                .find_map(|p| p.strip_prefix("page=")?.parse().ok())
        })
        .unwrap_or(1);
    let missing = || answer(404, None, &json!({"message": "Not Found"}));
    let by_name = |name: &str| {
        let found = world
            .repos
            .iter()
            .find(|(_, r)| r.name.eq_ignore_ascii_case(name));
        found.map(|(id, r)| (*id, r.clone()))
    };
    if path == "/graphql" {
        let query: Value = serde_json::from_slice(&bytes).unwrap();
        let v = &query["variables"];
        let name = format!(
            "{}/{}",
            v["owner"].as_str().unwrap(),
            v["name"].as_str().unwrap()
        );
        let Some((_, r)) = by_name(&name) else {
            return answer(
                200,
                None,
                &json!({"data": {"repository": null},
                "errors": [{"message": "Could not resolve"}]}),
            );
        };
        let n = |n: usize| json!({"totalCount": n});
        return answer(
            200,
            None,
            &json!({"data": {"repository": {
                "stargazerCount": r.stars.len(), "issuesOpen": n(1), "issuesClosed": n(2),
                "prsOpen": n(3), "prsClosed": n(4), "prsMerged": n(5), "releases": n(r.releases.len()),
                "defaultBranchRef": {"target": {"history": n(99)}},
            }}}),
        );
    }
    if let Some(owner) = path
        .strip_prefix("/users/")
        .and_then(|p| p.strip_suffix("/repos"))
    {
        let list: Vec<Value> = world
            .repos
            .iter()
            .filter(|(_, r)| r.name.starts_with(&format!("{owner}/")))
            .map(|(id, r)| repo_json(*id, r))
            .collect();
        return answer(200, None, &json!(list));
    }
    if let Some(name) = path.strip_prefix("/repos/") {
        return by_name(name).map_or_else(missing, |(id, r)| answer(200, None, &repo_json(id, &r)));
    }
    let Some(rest) = path.strip_prefix("/repositories/") else {
        return missing();
    };
    let (id, what) = rest.split_once('/').unwrap_or((rest, ""));
    let id: u64 = id.parse().unwrap();
    let Some(r) = world.repos.get(&id) else {
        return missing();
    };
    let stamp = |d: Day| format!("{d}T00:00:00Z");
    match what {
        "" => answer(200, None, &repo_json(id, r)),
        "stargazers/history" => history(r, world.today.unwrap(), page),
        "contributors" => {
            let link = "<http://x/c?per_page=1&anon=1&page=2>; rel=\"next\", \
                        <http://x/c?per_page=1&anon=1&page=42>; rel=\"last\"";
            answer(200, Some(link.into()), &json!([{"id": 1}]))
        }
        "releases" => {
            let list: Vec<Value> = r
                .releases
                .iter()
                .map(|(tag, n)| {
                    json!({"tag_name": tag, "published_at": stamp(r.created), "draft": false,
                           "assets": [{"download_count": n}]})
                })
                .collect();
            answer(200, None, &json!(list))
        }
        "traffic/views" | "traffic/clones" => {
            let kind = what.trim_start_matches("traffic/");
            let today = Day::of(tycho::date::now());
            let list: Vec<Value> = (0..14)
                .map(|n| json!({"timestamp": stamp(Day(today.0 - n)), "count": 5, "uniques": 2}))
                .collect();
            answer(200, None, &json!({"count": 70, "uniques": 9, kind: list}))
        }
        "traffic/popular/referrers" => answer(
            200,
            None,
            &json!([{"referrer": "news.ycombinator.com", "count": 9, "uniques": 8}]),
        ),
        "traffic/popular/paths" => answer(
            200,
            None,
            &json!([{"path": "/a/b", "title": "t", "count": 9, "uniques": 8}]),
        ),
        _ => missing(),
    }
}

/// Serves a router on a free local port, on its own thread.
pub fn serve(router: Router) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, router).await.unwrap();
        });
    });
    url
}

impl FakeGithub {
    pub fn start(today: &str) -> FakeGithub {
        let world = World {
            today: Day::parse(today),
            ..World::default()
        };
        let world = Arc::new(Mutex::new(world));
        let url = serve(Router::new().fallback(handle).with_state(world.clone()));
        FakeGithub { world, url }
    }

    pub fn config(&self) -> Github {
        Github {
            base: self.url.clone(),
            token: Some("test".into()),
            token_file: None,
            owner_token_files: BTreeMap::new(),
            unit: Duration::ZERO,
            traffic: true,
        }
    }

    pub fn add(&self, id: u64, name: &str, created: &str, stars: &[&str]) {
        let repo = FakeRepo {
            name: name.into(),
            created: Day::parse(created).unwrap(),
            stars: stars.iter().map(|s| Day::parse(s).unwrap()).collect(),
            admin: false,
            fork: false,
            releases: vec![("v1".into(), 10)],
        };
        self.world.lock().unwrap().repos.insert(id, repo);
    }

    pub fn repo(&self, id: u64, change: impl FnOnce(&mut FakeRepo)) {
        change(self.world.lock().unwrap().repos.get_mut(&id).unwrap());
    }

    pub fn star(&self, id: u64, day: &str) {
        self.repo(id, |r| r.stars.push(Day::parse(day).unwrap()));
    }

    pub fn unstar(&self, id: u64, day: &str) {
        self.repo(id, |r| {
            let day = Day::parse(day).unwrap();
            let i = r.stars.iter().position(|s| *s == day).unwrap();
            r.stars.remove(i);
        });
    }

    pub fn today(&self, day: &str) {
        self.world.lock().unwrap().today = Day::parse(day);
    }

    pub fn fault(
        &self,
        fault: impl FnMut(&str, &mut World) -> Option<Response<Body>> + Send + 'static,
    ) {
        self.world.lock().unwrap().fault = Some(Fault(Box::new(fault)));
    }

    pub fn heal(&self) {
        self.world.lock().unwrap().fault = None;
    }
}
