//! Sign-in, access control and pages.

mod common;
use common::github::serve;
use common::idp::{self, Idp};
use common::{TempDir, counts, day};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use tycho::collect::initial_status;
use tycho::oidc::{Key, Oidc, Settings};
use tycho::store::Store;
use tycho::web;
use ureq::Agent;

fn oidc(edit: impl FnOnce(&mut Settings)) -> (Idp, Result<Oidc, String>) {
    let key = Key::generate().1;
    let idp = idp::start(key.jwks());
    let mut settings = Settings {
        issuer: idp.lock().unwrap().url.clone(),
        client_id: idp::CLIENT.into(),
        key,
        public_url: "http://localhost:1".into(),
        subjects: vec!["alice".into(), "bob".into()],
        ca_file: None,
    };
    edit(&mut settings);
    (idp, Oidc::new(settings))
}

fn sign_in(idp: &Idp, oidc: &Oidc) -> Result<String, String> {
    let (url, browser) = oidc.login("/status")?;
    let answer = idp.lock().unwrap().approve(&url);
    let (secret, next) = oidc.callback(&answer, Some(&browser))?;
    assert_eq!(next, "/status");
    Ok(oidc.session(&secret).unwrap().subject)
}

#[test]
fn signs_in_with_every_fapi_requirement() {
    let (idp, oidc) = oidc(|_| {});
    let oidc = oidc.unwrap();
    // The fake server asserts everything about the requests, including the
    // first round without a DPoP nonce.
    assert_eq!(sign_in(&idp, &oidc).unwrap(), "alice");
    idp.lock().unwrap().subject = "bob".into();
    assert_eq!(sign_in(&idp, &oidc).unwrap(), "bob");
}

#[test]
fn rejects_bad_id_tokens() {
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 11] = [
        ("another issuer", |c| {
            c["iss"] = "https://evil.example".into()
        }),
        ("another client", |c| c["aud"] = "other".into()),
        ("another client", |c| {
            c["aud"] = json!(["tycho-client", "other"])
        }),
        ("another client", |c| c["aud"] = Value::Null),
        ("another sign-in", |c| c["nonce"] = "other".into()),
        ("another sign-in", |c| c["nonce"] = Value::Null),
        ("expired", |c| c["exp"] = (tycho::date::now() - 60).into()),
        ("expired", |c| c["exp"] = Value::Null),
        ("not valid yet", |c| {
            c["iat"] = (tycho::date::now() + 600).into()
        }),
        ("no subject", |c| c["sub"] = Value::Null),
        ("may not use Tycho", |c| c["sub"] = "mallory".into()),
    ];
    let (idp, oidc) = oidc(|_| {});
    let oidc = oidc.unwrap();
    for (expected, edit) in cases {
        idp.lock().unwrap().claims = Some(Box::new(edit));
        let e = sign_in(&idp, &oidc).unwrap_err();
        assert!(e.contains(expected), "{e:?} should contain {expected:?}");
    }
    idp.lock().unwrap().claims = None;
    let headers: [(&str, Edit); 4] = [
        ("not allowed", |h| h["alg"] = "none".into()),
        ("not allowed", |h| h["alg"] = "HS256".into()),
        ("not allowed", |h| h["alg"] = "RS256".into()),
        ("no valid signature", |h| h["kid"] = "unknown".into()),
    ];
    for (expected, edit) in headers {
        idp.lock().unwrap().header = Some(Box::new(edit));
        let e = sign_in(&idp, &oidc).unwrap_err();
        assert!(e.contains(expected), "{e:?} should contain {expected:?}");
    }
    idp.lock().unwrap().header = None;
    idp.lock().unwrap().break_signature = true;
    assert!(
        sign_in(&idp, &oidc)
            .unwrap_err()
            .contains("no valid signature")
    );
    idp.lock().unwrap().break_signature = false;
    idp.lock().unwrap().token_type = "Bearer".into();
    assert!(sign_in(&idp, &oidc).unwrap_err().contains("did not bind"));
    idp.lock().unwrap().token_type = "DPoP".into();
    assert!(sign_in(&idp, &oidc).is_ok());
}

#[test]
fn rejects_bad_callbacks() {
    let (idp, oidc) = oidc(|_| {});
    let oidc = oidc.unwrap();
    type Edit = fn(&mut HashMap<String, String>);
    let cases: [(&str, Edit); 7] = [
        ("no state", |a| drop(a.remove("state"))),
        ("expired or was already used", |a| {
            drop(a.insert("state".into(), "x".into()))
        }),
        ("configured sign-in server", |a| drop(a.remove("iss"))),
        ("configured sign-in server", |a| {
            drop(a.insert("iss".into(), "https://evil".into()))
        }),
        ("did not approve", |a| {
            drop(a.insert("error".into(), "access_denied".into()))
        }),
        ("no code", |a| drop(a.remove("code"))),
        ("invalid_grant", |a| {
            drop(a.insert("code".into(), "x".into()))
        }),
    ];
    for (expected, edit) in cases {
        let (url, browser) = oidc.login("/").unwrap();
        let mut answer = idp.lock().unwrap().approve(&url);
        edit(&mut answer);
        let e = oidc.callback(&answer, Some(&browser)).unwrap_err();
        assert!(e.contains(expected), "{e:?} should contain {expected:?}");
    }
    for browser in [None, Some("other")] {
        let (url, _) = oidc.login("/").unwrap();
        let answer = idp.lock().unwrap().approve(&url);
        assert!(
            oidc.callback(&answer, browser)
                .unwrap_err()
                .contains("another browser")
        );
    }
    // The same answer twice.
    let (url, browser) = oidc.login("/").unwrap();
    let answer = idp.lock().unwrap().approve(&url);
    let (secret, _) = oidc.callback(&answer, Some(&browser)).unwrap();
    assert!(oidc.callback(&answer, Some(&browser)).is_err());
    oidc.logout(&secret);
    assert!(oidc.session(&secret).is_none());
    assert!(oidc.session("guess").is_none());
}

#[test]
fn rejects_unsafe_settings_and_servers() {
    assert!(oidc(|s| s.subjects.clear()).1.is_err());
    assert!(oidc(|s| s.issuer = "http://sso.example".into()).1.is_err());
    assert!(
        oidc(|s| s.public_url = "http://tycho.example".into())
            .1
            .is_err()
    );
    let edits: [fn(&mut Value); 3] = [
        |m| m["issuer"] = "https://evil.example".into(),
        |m| m["token_endpoint"] = "http://evil.example/token".into(),
        |m| {
            drop(
                m.as_object_mut()
                    .unwrap()
                    .remove("pushed_authorization_request_endpoint"),
            )
        },
    ];
    for edit in edits {
        let (idp, oidc) = oidc(|_| {});
        idp.lock().unwrap().metadata = Some(Box::new(edit));
        assert!(oidc.unwrap().login("/").is_err());
    }
}

struct Site {
    _dir: TempDir,
    store: Store,
    url: String,
    internal: String,
    wake: Receiver<()>,
    agent: Agent,
}

fn site(oidc: Option<Oidc>) -> Site {
    let dir = TempDir::new();
    let store = Store::new(dir.path());
    let run = day("2026-12-27");
    store.track("a/b").unwrap();
    store.resolve("a/b", 1).unwrap();
    store
        .add_stars(1, run, 0, &counts(&[("2026-12-01", 5)]))
        .unwrap();
    store
        .add_stars(1, day("2026-12-30"), 0, &counts(&[("2026-12-01", 3)]))
        .unwrap();
    let hostile = "<script>alert(1)</script>\"'";
    store
        .update_meta(
            1,
            run,
            &[("name", "a/b".into()), ("description", hostile.into())],
        )
        .unwrap();
    let status = Arc::new(Mutex::new(initial_status(&store)));
    let (sender, wake) = sync_channel(1);
    let url = serve(web::router(web::app(
        store.clone(),
        status.clone(),
        sender,
        oidc,
    )));
    let internal = serve(web::internal_router(status));
    let agent = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    Site {
        _dir: dir,
        store,
        url,
        internal,
        wake,
        agent,
    }
}

struct Reply {
    status: u16,
    location: String,
    cookies: Vec<String>,
    policy: bool,
    body: String,
}

impl Site {
    fn reply(mut r: ureq::http::Response<ureq::Body>) -> Reply {
        let get = |n: &str| {
            r.headers()
                .get_all(n)
                .iter()
                .map(|v| v.to_str().unwrap().to_string())
                .collect()
        };
        let location: Vec<String> = get("location");
        let cookies = get("set-cookie");
        let policy = r.headers().contains_key("content-security-policy");
        let body = r.body_mut().read_to_string().unwrap();
        Reply {
            status: r.status().as_u16(),
            location: location.concat(),
            cookies,
            policy,
            body,
        }
    }

    fn get(&self, path: &str, cookie: &str) -> Reply {
        let url = format!("{}{path}", self.url);
        Self::reply(self.agent.get(url).header("cookie", cookie).call().unwrap())
    }

    fn post(&self, path: &str, cookie: &str, form: &[(&str, &str)]) -> Reply {
        let url = format!("{}{path}", self.url);
        let request = self.agent.post(url).header("cookie", cookie);
        Self::reply(request.send_form(form.iter().copied()).unwrap())
    }
}

fn csrf(body: &str) -> &str {
    body.split_once("name=\"csrf\" value=\"")
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0
}

const PAGES: [&str; 5] = ["/", "/repos/1", "/compare?id=1", "/admin", "/status"];

#[test]
fn pages_work_and_escape_foreign_text() {
    let s = site(None);
    for path in PAGES {
        let r = s.get(path, "");
        assert_eq!(r.status, 200, "{path}");
        assert!(r.policy);
        assert!(!r.body.contains("<script>alert"), "{path}");
    }
    assert!(s.get("/repos/1", "").body.contains("&lt;script&gt;alert"));
    assert_eq!(s.get("/repos/2", "").status, 404);
    assert_eq!(s.get("/api/repos/2", "").status, 404);
    let data: Value = serde_json::from_str(&s.get("/api/repos/1", "").body).unwrap();
    assert_eq!(data["removed"][0]["lost"], 2);
    assert_eq!(data["gaps"].as_array().unwrap().len(), 1);
}

#[test]
fn managing_needs_the_form_token_and_wakes_the_collector() {
    let s = site(None);
    let page = s.get("/admin", "").body;
    let token = csrf(&page);
    let track = |token: &str, pattern: &str| {
        s.post("/admin/track", "", &[("csrf", token), ("pattern", pattern)])
            .status
    };
    assert_eq!(track("wrong", "c/d"), 403);
    assert_eq!(track(token, "../etc"), 400);
    assert!(s.wake.try_recv().is_err());
    assert_eq!(track(token, "https://github.com/C/d"), 303);
    assert!(s.wake.try_recv().is_ok());
    assert!(s.store.tracked().unwrap().contains_key("c/d"));
    let form = [("csrf", token), ("pattern", "a/b")];
    assert_eq!(s.post("/admin/untrack", "", &form).status, 303);
    assert!(!s.store.tracked().unwrap().contains_key("a/b"));
    assert_eq!(s.store.stars(1).unwrap().len(), 2, "data stays");
}

#[test]
fn nothing_is_visible_without_signing_in() {
    let (idp, oidc) = oidc(|_| {});
    let s = site(Some(oidc.unwrap()));
    for path in PAGES {
        for cookie in ["", "__Host-tycho=guess"] {
            let r = s.get(path, cookie);
            assert_eq!(r.status, 303, "{path}");
            assert!(r.location.starts_with("/login?next=/"));
        }
    }
    assert_eq!(s.get("/api/repos/1", "").status, 401);
    assert_eq!(
        s.post("/admin/track", "", &[("pattern", "c/d")]).status,
        401
    );
    assert!(!s.get("/login", "").body.contains("/admin"));

    // The whole way through, as a browser would.
    let start = s.get("/auth/login?next=/status", "");
    assert_eq!(start.status, 303);
    let secret = start.cookies[0].split(';').next().unwrap().to_string();
    for flag in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
        assert!(start.cookies[0].contains(flag));
    }
    let answer = idp.lock().unwrap().approve(&start.location);
    let query: Vec<String> = answer.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let done = s.get(&format!("/auth/callback?{}", query.join("&")), &secret);
    assert_eq!((done.status, done.location.as_str()), (303, "/status"));
    let session = done.cookies[0].split(';').next().unwrap();
    for path in PAGES {
        assert_eq!(s.get(path, session).status, 200, "{path}");
    }
    let page = s.get("/admin", session).body;
    assert_eq!(
        s.post("/auth/logout", session, &[("csrf", csrf(&page))])
            .status,
        303
    );
    assert_eq!(s.get("/", session).status, 303);
}

#[test]
fn sign_in_cannot_forward_elsewhere() {
    let (_idp, oidc) = oidc(|_| {});
    let s = site(Some(oidc.unwrap()));
    for next in [
        "https://evil.example",
        "//evil.example",
        "/%5Cevil.example",
        "/%0d%0ax",
    ] {
        let body = s.get(&format!("/login?next={next}"), "").body;
        assert!(body.contains("href=\"/auth/login?next=/\""), "{next}");
    }
    let r = s
        .agent
        .get(format!("{}/auth/login", s.url))
        .header("sec-fetch-site", "cross-site");
    assert_eq!(Site::reply(r.call().unwrap()).location, "/login");
}

#[test]
fn metrics_are_on_the_internal_port_only() {
    let s = site(None);
    let get =
        |path: &str| Site::reply(s.agent.get(format!("{}{path}", s.internal)).call().unwrap());
    assert_eq!(get("/healthz").body, "ok\n");
    let text = get("/metrics").body;
    assert!(text.contains("\ntycho_missed_days 2\n"), "{text}");
    assert!(text.contains("\ntycho_tracked_repositories 1\n"), "{text}");
    assert_eq!(s.get("/metrics", "").status, 404);
}
