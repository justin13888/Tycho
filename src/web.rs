//! Pages, the JSON behind the charts, and sign-in.

use crate::collect::{SharedStatus, Status};
use crate::date::{Day, format_time, now};
use crate::oidc::{Oidc, SESSION_SECS, random};
use crate::series::{Summary, detail};
use crate::store::{Store, parse_pattern};
use axum::extract::{Form, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;

const SCRIPT: &str = include_str!("assets/app.js");
const STYLE: &str = include_str!("assets/style.css");
const SESSION: &str = "__Host-tycho";
const LOGIN: &str = "__Host-tycho-login";

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' blob: https://github.com https://avatars.githubusercontent.com; \
    connect-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

pub struct AppState {
    store: Store,
    status: SharedStatus,
    wake: SyncSender<()>,
    oidc: Option<Oidc>,
    /// Protects forms when sign-in is turned off.
    csrf: String,
}

pub type App = Arc<AppState>;

/// Creates the shared state of the pages.
pub fn app(store: Store, status: SharedStatus, wake: SyncSender<()>, oidc: Option<Oidc>) -> App {
    Arc::new(AppState {
        store,
        status,
        wake,
        oidc,
        csrf: random(),
    })
}

/// Who is asking. `subject` is `None` when sign-in is turned off.
#[derive(Clone)]
struct User {
    subject: Option<String>,
    csrf: String,
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/repos/{id}", get(repo))
        .route("/compare", get(compare))
        .route("/status", get(status))
        .route("/admin", get(admin))
        .route("/admin/track", post(track))
        .route("/admin/untrack", post(untrack))
        .route("/api/repos/{id}", get(api_repo))
        .route("/auth/logout", post(logout))
        .route_layer(middleware::from_fn_with_state(app.clone(), guard))
        // Everything below works without a session.
        .route("/login", get(login_page))
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route(
            "/assets/app.js",
            get(|| asset("text/javascript; charset=utf-8", SCRIPT)),
        )
        .route(
            "/assets/style.css",
            get(|| asset("text/css; charset=utf-8", STYLE)),
        )
        .layer(middleware::from_fn(security_headers))
        .with_state(app)
}

/// Metrics and health, on a port that is not exposed.
pub fn internal_router(status: SharedStatus) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/metrics", get(metrics))
        .with_state(status)
}

async fn metrics(State(status): State<SharedStatus>) -> Response {
    let text = crate::metrics::render(&status.lock().unwrap());
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response()
}

async fn asset(kind: &'static str, content: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        content,
    )
        .into_response()
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, value.parse().unwrap());
    }
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert("no-store".parse().unwrap());
    response
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('='))
}

fn set_cookie(name: &str, value: &str, seconds: i64) -> String {
    format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age={seconds}")
}

fn redirect(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response()
}

/// Only paths on this site, so that sign-in cannot forward to another one.
fn local_path(path: Option<&str>) -> &str {
    path.filter(|p| {
        p.starts_with('/')
            && !p.starts_with("//")
            && !p.contains('\\')
            && p.bytes().all(|b| b.is_ascii_graphic())
    })
    .unwrap_or("/")
}

async fn guard(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let user = match &app.oidc {
        None => Some(User {
            subject: None,
            csrf: app.csrf.clone(),
        }),
        Some(oidc) => cookie(request.headers(), SESSION)
            .and_then(|secret| oidc.session(secret))
            .map(|s| User {
                subject: Some(s.subject),
                csrf: s.csrf,
            }),
    };
    let Some(user) = user else {
        let path = request.uri().path();
        if path.starts_with("/api/") || request.method() != axum::http::Method::GET {
            return (StatusCode::UNAUTHORIZED, "sign in first\n").into_response();
        }
        let wanted = request.uri().path_and_query().map_or("/", |p| p.as_str());
        let wanted: String = wanted
            .replace('%', "%25")
            .replace('&', "%26")
            .replace('#', "%23");
        return redirect(&format!("/login?next={wanted}"));
    };
    request.extensions_mut().insert(user);
    next.run(request).await
}

fn html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// 12345 as "12,345".
fn number(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

fn maybe(n: Option<i64>) -> String {
    n.map_or("n/a".into(), number)
}

fn page(title: &str, user: Option<&User>, main: &str, body: &str) -> Response {
    let mut nav = String::new();
    if let Some(user) = user {
        for (path, name) in [
            ("/", "Repositories"),
            ("/compare", "Compare"),
            ("/admin", "Manage"),
            ("/status", "Status"),
        ] {
            let current = if name == title {
                " aria-current=\"page\""
            } else {
                ""
            };
            let _ = write!(nav, "<a href=\"{path}\"{current}>{name}</a>");
        }
        nav = format!("<nav>{nav}</nav>");
        if user.subject.is_some() {
            let _ = write!(
                nav,
                "<form method=\"post\" action=\"/auth/logout\"><input type=\"hidden\" name=\"csrf\" \
                 value=\"{}\"><button>Sign out</button></form>",
                user.csrf
            );
        }
    }
    let title = html(title);
    let text = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title} · Tycho</title><link rel=\"stylesheet\" href=\"/assets/style.css\">\
         <script src=\"/assets/app.js\"></script></head><body>\
         <header><a class=\"brand\" href=\"/\">Tycho</a>{nav}\
         <button id=\"theme\" type=\"button\" aria-label=\"Switch between light and dark\">◐</button></header>\
         <main{main}>{body}</main></body></html>"
    );
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], text).into_response()
}

fn message(status: StatusCode, title: &str, user: Option<&User>, text: &str) -> Response {
    let body = format!(
        "<section class=\"card\"><h1>{}</h1><p>{}</p><a class=\"button\" href=\"/\">Continue</a></section>",
        html(title),
        html(text)
    );
    let mut response = page(title, user, "", &body);
    *response.status_mut() = status;
    response
}

fn failure(user: &User, e: &std::io::Error) -> Response {
    eprintln!("error: {e}");
    message(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Cannot read the data",
        Some(user),
        &e.to_string(),
    )
}

/// The run date that should be complete by now, allowing an hour to finish.
fn expected_run() -> i32 {
    Day::run_of(now() - 3600).0
}

fn state_of(r: &Summary, status: &Status) -> (&'static str, String) {
    if let Some(problem) = &r.problem {
        return ("bad", format!("Data damaged: {problem}"));
    }
    if !status.tracked.contains(&r.id) {
        return ("", "Not tracked any more".into());
    }
    match r.last_run {
        None => ("bad", "Nothing collected".into()),
        Some(run) if run < expected_run() => ("bad", format!("Last collected {}", Day(run))),
        Some(run) if !r.gaps.is_empty() => ("warn", format!("Collected {}, with gaps", Day(run))),
        Some(run) => ("ok", format!("Collected {}", Day(run))),
    }
}

async fn index(State(app): State<App>, Extension(user): Extension<User>) -> Response {
    let status = app.status.lock().unwrap().clone();
    let mut repos: Vec<&Summary> = status.repos.values().collect();
    repos.sort_by_key(|r| std::cmp::Reverse(r.stars));
    let mut rows = String::new();
    for r in &repos {
        let (class, text) = state_of(r, &status);
        let _ = write!(
            rows,
            "<tr><td><a href=\"/repos/{}\">{}</a></td><td class=\"n\">{}</td><td class=\"n\">{}</td>\
             <td class=\"n\">{}</td><td><span class=\"badge {class}\">{}</span></td></tr>",
            r.id,
            html(&r.name),
            maybe(r.stars),
            number(r.gained),
            maybe(r.lost),
            html(&text)
        );
    }
    let body = if repos.is_empty() {
        "<section class=\"card\"><h1>Nothing here yet</h1><p>Add a repository, and its whole star \
         history appears within a minute.</p><a class=\"button\" href=\"/admin\">Add a repository</a></section>"
            .to_string()
    } else {
        format!(
            "<section class=\"card scroll\"><h1>Repositories</h1><table><thead><tr><th>Name</th>\
             <th class=\"n\">Stars</th><th class=\"n\">Gained, 7 days</th><th class=\"n\">Lost, 7 days</th>\
             <th>State</th></tr></thead><tbody>{rows}</tbody></table></section>"
        )
    };
    page("Repositories", Some(&user), "", &body)
}

async fn repo(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<u64>,
) -> Response {
    let (meta, observations) = match (app.store.meta(id), app.store.stars(id)) {
        (Ok(meta), Ok(stars)) => (meta, stars),
        (Err(e), _) | (_, Err(e)) => return failure(&user, &e),
    };
    if meta.is_empty() && observations.is_empty() {
        return message(
            StatusCode::NOT_FOUND,
            "Not found",
            Some(&user),
            "No such repository.",
        );
    }
    let metrics = match app.store.metrics(id) {
        Ok(metrics) => metrics,
        Err(e) => return failure(&user, &e),
    };
    let detail = match detail(&app.store, id) {
        Ok(detail) => detail.unwrap_or_default(),
        Err(e) => return failure(&user, &e),
    };
    let field = |name: &str| html(meta.get(name).map_or("", String::as_str));
    let or_none = |text: String| if text.is_empty() { "None".into() } else { text };
    let last = metrics.last();
    let current = |name: &str| maybe(last.and_then(|m| m.get(name)));
    let stars = maybe(observations.last().map(|o| o.total));
    let week = |name: &str| detail["week"][name].as_i64();
    let waiting = |n: Option<i64>| n.map_or("after a week".into(), number);
    let name = meta.get("name").cloned().unwrap_or_else(|| id.to_string());
    let owner = name.split('/').next().unwrap_or("").to_string();
    let tags: String = meta
        .get("topics")
        .map(|t| {
            t.split_whitespace()
                .map(|t| format!("<span>{}</span>", html(t)))
                .collect()
        })
        .unwrap_or_default();
    let fact = |name: &str, value: &str| format!("<div><dt>{name}</dt><dd>{value}</dd></div>");
    let facts = [
        fact("Stars", &stars),
        fact("Forks", &current("forks")),
        fact("Contributors", &current("contributors")),
        fact("Watchers", &current("watchers")),
        fact("Open issues", &current("issues_open")),
        fact("Open pull requests", &current("prs_open")),
        fact("Language", &or_none(field("language"))),
        fact("License", &or_none(field("license"))),
        fact("Created", field("created").get(..10).unwrap_or("")),
        fact(
            "Last push",
            last.and_then(|m| m.pushed_at.get(..10)).unwrap_or("n/a"),
        ),
    ]
    .concat();
    let lost = week("lost").map_or("from tomorrow".into(), |n| {
        if n > 0 { number(-n) } else { "0".into() }
    });
    let week_rows = [
        fact("Stars gained", &format!("+{}", maybe(week("gained")))),
        fact("Stars lost", &lost),
        fact("Commits", &waiting(week("commits"))),
        fact("Issues closed", &waiting(week("issues_closed"))),
        fact("Pull requests merged", &waiting(week("prs_merged"))),
    ]
    .concat();
    let archived = if field("archived") == "true" {
        " (archived)"
    } else {
        ""
    };
    let topics = if tags.is_empty() {
        String::new()
    } else {
        format!("<h3>Topics</h3><div class=\"tags\">{tags}</div>")
    };
    let (safe, owner) = (html(&name), html(&owner));
    let body = format!(
        "<div class=\"repo\"><div>\
         <section class=\"card overview\"><div><span class=\"muted\">since {created}</span>\
         <h1 class=\"wrap\">{safe}{archived}</h1><p class=\"wrap\">{description}</p>\
         <div class=\"big\"><div><b>{stars}</b>stars</div><div><b>{forks}</b>forks</div>\
         <div><b>{contributors}</b>contributors</div></div></div>\
         <div><div id=\"radar\" class=\"chart\"></div><p class=\"note\">Logarithmic. The outer edge is 100,000 \
         stars, 20,000 forks, 5,000 contributors, and 1,000 new stars or 500 commits a week.</p></div></section>\
         <div class=\"row between\"><div class=\"row\" id=\"ranges\"></div>\
         <a href=\"/compare?id={id}\">Compare with other repositories</a></div><br>\
         <div id=\"charts\"></div></div>\
         <aside><img class=\"avatar\" src=\"https://github.com/{owner}.png?size=144\" alt=\"\">\
         <dl class=\"facts\">{facts}</dl><h3>Last 7 days</h3><dl class=\"week\">{week_rows}</dl>{topics}\
         <h3>Links</h3><a href=\"https://github.com/{safe}\" rel=\"noreferrer\">View on GitHub</a></aside></div>",
        created = field("created").get(..10).unwrap_or("unknown"),
        description = field("description"),
        forks = current("forks"),
        contributors = current("contributors"),
    );
    page(&name, Some(&user), &format!(" data-repo=\"{id}\""), &body)
}

async fn api_repo(State(app): State<App>, Path(id): Path<u64>) -> Response {
    match detail(&app.store, id) {
        Ok(Some(detail)) => (
            [(header::CONTENT_TYPE, "application/json")],
            detail.to_string(),
        )
            .into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no such repository\n").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn compare(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Query(chosen): Query<Vec<(String, String)>>,
) -> Response {
    let status = app.status.lock().unwrap().clone();
    let mut repos: Vec<&Summary> = status.repos.values().collect();
    repos.sort_by_key(|r| std::cmp::Reverse(r.stars));
    let chosen: Vec<u64> = chosen
        .iter()
        .filter(|(k, _)| k == "id")
        .filter_map(|(_, v)| v.parse().ok())
        .collect();
    let boxes: String = repos
        .iter()
        .map(|r| {
            let checked = if chosen.contains(&r.id) { " checked" } else { "" };
            let (id, name) = (r.id, html(&r.name));
            format!("<label><input type=\"checkbox\" name=\"id\" value=\"{id}\"{checked}> {name}</label>")
        })
        .collect();
    let body = format!(
        "<form class=\"card\"><h1>Compare</h1><p class=\"note\">Choose up to eight repositories.</p>\
         <div class=\"pick\">{boxes}</div><p><button>Show</button></p></form>\
         <div class=\"row\" id=\"ranges\"></div><br><div id=\"charts\"></div>"
    );
    page("Compare", Some(&user), " data-compare", &body)
}

async fn status(State(app): State<App>, Extension(user): Extension<User>) -> Response {
    let status = app.status.lock().unwrap().clone();
    let runs = match app.store.recent_runs() {
        Ok(runs) => runs,
        Err(e) => return failure(&user, &e),
    };
    let time = |t: Option<i64>| t.map_or("Never".into(), |t| format_time(t).replace('T', " "));
    let badge = |class: &str, text: String| format!("<span class=\"badge {class}\">{text}</span>");
    let state = if status.running {
        badge("", "Collecting now".into())
    } else if status.failing > 0 {
        badge(
            "bad",
            format!("{} failed in the last run, will retry", status.failing),
        )
    } else if status
        .last_success
        .is_none_or(|t| Day::run_of(t).0 < expected_run())
    {
        badge("bad", "The last complete run is too old".into())
    } else {
        badge("ok", "Working".into())
    };
    let token = match status.limits.token_expires {
        None => "No expiry date known".into(),
        Some(t) => {
            let days = (t - now()) / 86_400;
            let class = if days < 14 {
                "bad"
            } else if days < 30 {
                "warn"
            } else {
                "ok"
            };
            badge(class, format!("Expires {} (in {days} days)", Day::of(t)))
        }
    };
    let remaining = status
        .limits
        .remaining
        .map_or("Not known yet".into(), number);
    let mut gaps = String::new();
    for r in status.repos.values() {
        for (from, to) in r.gaps.iter().rev().take(20) {
            let _ = write!(
                gaps,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"n\">{}</td></tr>",
                html(&r.name),
                Day(*from),
                Day(*to),
                to - from + 1
            );
        }
    }
    let gaps = if gaps.is_empty() {
        "<p>No missed days.</p>".into()
    } else {
        format!(
            "<p class=\"note\">Stars gained in a gap are still known day by day. Stars lost in it are \
             only known as a total.</p><table><thead><tr><th>Repository</th><th>From</th><th>To</th>\
             <th class=\"n\">Days</th></tr></thead><tbody>{gaps}</tbody></table>"
        )
    };
    let rows: String = runs
        .iter()
        .rev()
        .take(50)
        .map(|l| {
            let name = l.id.map_or(String::new(), |id| {
                status
                    .repos
                    .get(&id)
                    .map_or(id.to_string(), |r| r.name.clone())
            });
            let class = if l.kind == "fail" { "bad" } else { "ok" };
            format!(
                "<tr><td class=\"time\">{}</td><td>{}</td><td>{}</td><td class=\"wrap\">{}</td></tr>",
                format_time(l.time).replace('T', " "),
                badge(
                    class,
                    if l.kind == "fail" {
                        "Failure".into()
                    } else {
                        "Run".into()
                    }
                ),
                html(&name),
                html(&l.detail)
            )
        })
        .collect();
    let recovered = if app.store.root().join("recovered.log").exists() {
        "<p class=\"note\">An interrupted write was repaired in the past. Details are in \
         recovered.log in the data directory.</p>"
    } else {
        ""
    };
    let body = format!(
        "<section class=\"card\"><h1>Status</h1><p>{state}</p><dl class=\"facts\">\
         <div><dt>Last complete run</dt><dd>{}</dd></div><div><dt>Last run</dt><dd>{}</dd></div>\
         <div><dt>GitHub token</dt><dd>{token}</dd></div>\
         <div><dt>Requests left this hour</dt><dd>{remaining}</dd></div></dl>{recovered}</section>\
         <section class=\"card scroll\"><h2>Missed days</h2>{gaps}</section>\
         <section class=\"card scroll\"><h2>Recent activity</h2><table><thead><tr><th>Time</th><th>Kind</th>\
         <th>Repository</th><th>Detail</th></tr></thead><tbody>{rows}</tbody></table></section>",
        time(status.last_success),
        time(status.last_finished),
    );
    page("Status", Some(&user), "", &body)
}

async fn admin(State(app): State<App>, Extension(user): Extension<User>) -> Response {
    let tracked = match app.store.tracked() {
        Ok(tracked) => tracked,
        Err(e) => return failure(&user, &e),
    };
    let csrf = &user.csrf;
    let rows: String = tracked
        .iter()
        .map(|(pattern, id)| {
            let name = html(pattern);
            let state = match id {
                Some(id) => format!("<a href=\"/repos/{id}\">Open</a>"),
                None if pattern.ends_with("/*") => "All public repositories, except forks".into(),
                None => "Waiting for the first collection".into(),
            };
            format!(
                "<tr><td>{name}</td><td>{state}</td><td class=\"n\"><form method=\"post\" action=\"/admin/untrack\">\
                 <input type=\"hidden\" name=\"csrf\" value=\"{csrf}\"><input type=\"hidden\" name=\"pattern\" \
                 value=\"{name}\"><button aria-label=\"Stop tracking {name}\">Stop tracking</button></form></td></tr>"
            )
        })
        .collect();
    let body = format!(
        "<section class=\"card\"><h1>Manage</h1><p class=\"note\">Enter owner/name, a GitHub address, or \
         owner/* for all public repositories of an owner that are not forks.</p>\
         <form method=\"post\" action=\"/admin/track\" class=\"row\"><input type=\"hidden\" name=\"csrf\" \
         value=\"{csrf}\"><input name=\"pattern\" required maxlength=\"200\" aria-label=\"Repository\" \
         placeholder=\"owner/name\" autocomplete=\"off\"><button>Track</button></form></section>\
         <section class=\"card scroll\"><h2>Tracked</h2><p class=\"note\">Recorded data stays when you stop \
         tracking. You can start again at any time.</p><table><tbody>{rows}</tbody></table></section>"
    );
    page("Manage", Some(&user), "", &body)
}

type Fields = HashMap<String, String>;

fn change(app: &App, user: &User, form: &Fields, add: bool) -> Response {
    if form.get("csrf") != Some(&user.csrf) {
        let text = "The form has expired. Go back and try again.";
        return message(StatusCode::FORBIDDEN, "Not changed", Some(user), text);
    }
    let input = form.get("pattern").map_or("", String::as_str);
    let Some(pattern) = parse_pattern(input) else {
        let text = "That is neither owner/name nor owner/*.";
        return message(StatusCode::BAD_REQUEST, "Not changed", Some(user), text);
    };
    let result = if add {
        app.store.track(&pattern)
    } else {
        app.store.untrack(&pattern)
    };
    if let Err(e) = result {
        return failure(user, &e);
    }
    // Full means that a collection is already due.
    let _ = app.wake.try_send(());
    redirect("/admin")
}

async fn track(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Form(form): Form<Fields>,
) -> Response {
    change(&app, &user, &form, true)
}

async fn untrack(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Form(form): Form<Fields>,
) -> Response {
    change(&app, &user, &form, false)
}

async fn login_page(State(app): State<App>, Query(query): Query<Fields>) -> Response {
    if app.oidc.is_none() {
        return redirect("/");
    }
    let next = local_path(query.get("next").map(String::as_str));
    let next = next
        .replace('%', "%25")
        .replace('&', "%26")
        .replace('#', "%23")
        .replace('+', "%2B");
    let body = format!(
        "<section class=\"card\"><h1>Sign in</h1><p>Star history for the repositories you track.</p>\
         <a class=\"button\" href=\"/auth/login?next={}\">Sign in</a></section>",
        html(&next)
    );
    page("Sign in", None, "", &body)
}

async fn login(
    State(app): State<App>,
    Query(query): Query<Fields>,
    headers: HeaderMap,
) -> Response {
    // Other sites must not start a sign-in on someone's behalf.
    let site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    if app.oidc.is_none() || site.is_some_and(|s| s != "same-origin" && s != "none") {
        return redirect("/login");
    }
    let next = local_path(query.get("next").map(String::as_str)).to_string();
    match blocking(app, move |oidc| oidc.login(&next)).await {
        Ok((url, secret)) => {
            let cookie = set_cookie(LOGIN, &secret, 600);
            ([(header::SET_COOKIE, cookie)], redirect(&url)).into_response()
        }
        Err(e) => sign_in_failed(StatusCode::BAD_GATEWAY, &e),
    }
}

async fn callback(
    State(app): State<App>,
    Query(query): Query<Fields>,
    headers: HeaderMap,
) -> Response {
    if app.oidc.is_none() {
        return redirect("/");
    }
    let browser = cookie(&headers, LOGIN).map(String::from);
    let forget = set_cookie(LOGIN, "", 0);
    match blocking(app, move |oidc| oidc.callback(&query, browser.as_deref())).await {
        Ok((secret, next)) => {
            let mut response = redirect(&next);
            for cookie in [set_cookie(SESSION, &secret, SESSION_SECS), forget] {
                response
                    .headers_mut()
                    .append(header::SET_COOKIE, cookie.parse().unwrap());
            }
            response
        }
        Err(e) => sign_in_failed(StatusCode::FORBIDDEN, &e),
    }
}

fn sign_in_failed(status: StatusCode, e: &str) -> Response {
    eprintln!("sign-in failed: {}", crate::store::escape(e));
    message(status, "Sign-in failed", None, &format!("Reason: {e}."))
}

/// Runs a sign-in step, which waits for the network, off the main thread.
async fn blocking<T: Send + 'static>(
    app: App,
    step: impl FnOnce(&Oidc) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let task = tokio::task::spawn_blocking(move || match &app.oidc {
        Some(oidc) => step(oidc),
        None => Err("sign-in is turned off".into()),
    });
    task.await.unwrap_or_else(|_| Err("internal error".into()))
}

async fn logout(
    State(app): State<App>,
    Extension(user): Extension<User>,
    headers: HeaderMap,
    Form(form): Form<Fields>,
) -> Response {
    if form.get("csrf") == Some(&user.csrf)
        && let (Some(oidc), Some(secret)) = (&app.oidc, cookie(&headers, SESSION))
    {
        oidc.logout(secret);
    }
    (
        [(header::SET_COOKIE, set_cookie(SESSION, "", 0))],
        redirect("/login"),
    )
        .into_response()
}
