//! A fake FAPI 2.0 server that checks what Tycho sends, and can misbehave.

use super::github::serve;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::Response;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::rand::SystemRandom;
use ring::signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tycho::date::now;

pub const CLIENT: &str = "tycho-client";
pub const NONCE: &str = "server-nonce";

type Edit = Box<dyn Fn(&mut Value) + Send>;

pub struct Server {
    pub url: String,
    /// The public key Tycho registered.
    pub client_jwks: Value,
    key: Ed25519KeyPair,
    jtis: HashSet<String>,
    /// request_uri -> pushed parameters
    pushed: HashMap<String, HashMap<String, String>>,
    codes: HashMap<String, HashMap<String, String>>,
    pub subject: String,
    /// Changes the ID token claims or header before signing.
    pub claims: Option<Edit>,
    pub header: Option<Edit>,
    pub break_signature: bool,
    pub token_type: String,
    pub metadata: Option<Edit>,
}

pub type Idp = Arc<Mutex<Server>>;

pub fn start(client_jwks: Value) -> Idp {
    let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let server = Arc::new(Mutex::new(Server {
        url: String::new(),
        client_jwks,
        key: Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap(),
        jtis: HashSet::new(),
        pushed: HashMap::new(),
        codes: HashMap::new(),
        subject: "alice".into(),
        claims: None,
        header: None,
        break_signature: false,
        token_type: "DPoP".into(),
        metadata: None,
    }));
    let url = serve(Router::new().fallback(handle).with_state(server.clone()));
    server.lock().unwrap().url = url;
    server
}

fn part(token: &str, n: usize) -> Value {
    serde_json::from_slice(&B64.decode(token.split('.').nth(n).unwrap()).unwrap()).unwrap()
}

/// Verifies an ES256 JWT against a JWK.
fn check(token: &str, jwk: &Value) {
    let (message, sig) = token.rsplit_once('.').unwrap();
    let get = |n: &str| B64.decode(jwk[n].as_str().unwrap()).unwrap();
    let point = [vec![4], get("x"), get("y")].concat();
    UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
        .verify(message.as_bytes(), &B64.decode(sig).unwrap())
        .expect("signature");
    assert_eq!(part(token, 0)["alg"], "ES256");
}

pub fn decode(form: &str) -> HashMap<String, String> {
    let decode = |s: &str| {
        let bytes = s.replace('+', " ").into_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    let pairs = form.split('&').filter_map(|p| p.split_once('='));
    pairs.map(|(k, v)| (decode(k), decode(v))).collect()
}

fn hash(text: &str) -> String {
    B64.encode(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()))
}

impl Server {
    fn authenticate(&mut self, form: &HashMap<String, String>) {
        let assertion = &form["client_assertion"];
        check(assertion, &self.client_jwks["keys"][0]);
        assert_eq!(
            part(assertion, 0)["kid"],
            self.client_jwks["keys"][0]["kid"]
        );
        let claims = part(assertion, 1);
        assert_eq!(claims["iss"], CLIENT);
        assert_eq!(claims["sub"], CLIENT);
        // FAPI 2.0: the issuer as a plain string, nothing else.
        assert_eq!(claims["aud"], self.url.as_str());
        assert!(claims["exp"].as_i64().unwrap() <= now() + 60);
        assert!(
            self.jtis.insert(claims["jti"].as_str().unwrap().into()),
            "jti reused"
        );
        assert_eq!(form["client_id"], CLIENT);
    }

    /// Returns the thumbprint of the proof key, or `None` if the nonce is missing.
    fn proof(&mut self, proof: &str, url: &str) -> Option<String> {
        let header = part(proof, 0);
        assert_eq!(header["typ"], "dpop+jwt");
        check(proof, &header["jwk"]);
        assert!(header["jwk"]["d"].is_null());
        let claims = part(proof, 1);
        assert_eq!(claims["htm"], "POST");
        assert_eq!(claims["htu"], url);
        assert!(
            self.jtis.insert(claims["jti"].as_str().unwrap().into()),
            "jti reused"
        );
        let (x, y) = (header["jwk"]["x"].as_str()?, header["jwk"]["y"].as_str()?);
        let print = hash(&format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#
        ));
        (claims["nonce"] == NONCE).then_some(print)
    }

    /// Plays the person approving the request in the browser.
    pub fn approve(&mut self, url: &str) -> HashMap<String, String> {
        let query = decode(url.split_once('?').unwrap().1);
        let mut names: Vec<_> = query.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["client_id", "request_uri"],
            "nothing else in the front channel"
        );
        let request = self.pushed.remove(&query["request_uri"]).unwrap();
        let code = tycho::oidc::random();
        let state = request["state"].clone();
        self.codes.insert(code.clone(), request);
        [("code", code), ("state", state), ("iss", self.url.clone())]
            .map(|(k, v)| (k.to_string(), v))
            .into()
    }

    fn id_token(&self, nonce: &str) -> String {
        let mut header = json!({"alg": "EdDSA", "kid": "k1"});
        let mut claims = json!({
            "iss": self.url, "aud": CLIENT, "sub": self.subject, "nonce": nonce,
            "iat": now(), "exp": now() + 300,
        });
        if let Some(edit) = &self.header {
            edit(&mut header);
        }
        if let Some(edit) = &self.claims {
            edit(&mut claims);
        }
        let text = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(claims.to_string())
        );
        let mut signature = self.key.sign(text.as_bytes()).as_ref().to_vec();
        if self.break_signature {
            signature[5] ^= 1;
        }
        format!("{text}.{}", B64.encode(signature))
    }
}

fn reply(status: u16, body: &Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("dpop-nonce", NONCE)
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn handle(State(server): State<Idp>, request: Request) -> Response<Body> {
    let path = request.uri().path().to_string();
    let dpop = request
        .headers()
        .get("dpop")
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap();
    let form = decode(std::str::from_utf8(&bytes).unwrap());
    let mut s = server.lock().unwrap();
    let url = s.url.clone();
    match path.as_str() {
        "/.well-known/openid-configuration" => {
            let mut metadata = json!({
                "issuer": url, "authorization_endpoint": format!("{url}/authorize"),
                "token_endpoint": format!("{url}/token"), "jwks_uri": format!("{url}/jwks"),
                "pushed_authorization_request_endpoint": format!("{url}/par"),
            });
            if let Some(edit) = &s.metadata {
                edit(&mut metadata);
            }
            reply(200, &metadata)
        }
        "/jwks" => {
            let x = B64.encode(s.key.public_key());
            reply(
                200,
                &json!({"keys": [
                {"kty": "OKP", "crv": "Ed25519", "kid": "k1", "alg": "EdDSA", "x": x}]}),
            )
        }
        "/par" | "/token" => {
            s.authenticate(&form);
            let Some(print) = s.proof(&dpop.unwrap(), &format!("{url}{path}")) else {
                return reply(400, &json!({"error": "use_dpop_nonce"}));
            };
            if path == "/par" {
                assert_eq!(form["dpop_jkt"], print);
                assert_eq!(form["code_challenge_method"], "S256");
                assert_eq!(form["response_type"], "code");
                assert!(form["nonce"].len() <= 64);
                let uri = format!(
                    "urn:ietf:params:oauth:request_uri:{}",
                    tycho::oidc::random()
                );
                s.pushed.insert(uri.clone(), form);
                return reply(201, &json!({"request_uri": uri, "expires_in": 60}));
            }
            let Some(request) = s.codes.remove(&form["code"]) else {
                return reply(400, &json!({"error": "invalid_grant"}));
            };
            assert_eq!(hash(&form["code_verifier"]), request["code_challenge"]);
            assert_eq!(form["redirect_uri"], request["redirect_uri"]);
            assert_eq!(request["dpop_jkt"], print);
            let token = s.id_token(&request["nonce"]);
            reply(
                200,
                &json!({"access_token": "unused", "token_type": s.token_type, "id_token": token}),
            )
        }
        _ => reply(404, &json!({})),
    }
}
