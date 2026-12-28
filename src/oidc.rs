//! Sign-in as an OpenID Connect client under the FAPI 2.0 Security Profile:
//! pushed authorization requests, PKCE, `private_key_jwt`, DPoP and `iss`
//! checking. There are deliberately no fallbacks for servers that lack them.
//!
//! The access token is never used: Tycho only needs to know who signed in.

use crate::date::now;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, parse_pem};

const LOGIN_SECS: i64 = 600;
pub const SESSION_SECS: i64 = 12 * 3600;
const MAX_PENDING: usize = 500;
const MAX_SESSIONS: usize = 100;
const METADATA_SECS: i64 = 3600;
/// How far the two clocks may differ.
const LEEWAY: i64 = 30;

/// Shown to the person signing in, and logged.
pub type Error = String;
type Result<T> = std::result::Result<T, Error>;

pub struct Key {
    pair: Ed25519KeyPair,
    jwk: Value,
    thumbprint: String,
}

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(text: &str) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| "invalid base64url".into())
}

fn sha256(bytes: impl AsRef<[u8]>) -> Vec<u8> {
    digest(&SHA256, bytes.as_ref()).as_ref().to_vec()
}

pub fn random() -> String {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system provides random numbers");
    b64(bytes)
}

impl Key {
    pub fn generate() -> (String, Key) {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("the system provides random numbers");
        let base64 = STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = base64
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        );
        let key = Key::from_der(der.as_ref()).expect("a fresh key is valid");
        (pem, key)
    }

    fn from_der(der: &[u8]) -> Result<Key> {
        // "Maybe unchecked": keys from OpenSSL and Go do not include the public half.
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(der)
            .map_err(|e| format!("not an Ed25519 private key in PKCS#8 form: {e}"))?;
        let x = b64(pair.public_key());
        // RFC 7638: exactly these members, in this order.
        let canonical = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
        let jwk = json!({"kty": "OKP", "crv": "Ed25519", "x": x});
        Ok(Key {
            pair,
            jwk,
            thumbprint: b64(sha256(canonical)),
        })
    }

    pub fn from_pem(pem: &str) -> Result<Key> {
        let body: String = pem
            .lines()
            .skip_while(|l| l.trim() != "-----BEGIN PRIVATE KEY-----")
            .skip(1)
            .take_while(|l| !l.starts_with("-----"))
            .map(str::trim)
            .collect();
        let der = STANDARD
            .decode(body)
            .map_err(|_| "the private key is not valid PEM")?;
        Key::from_der(&der)
    }

    /// The public half, as the JWKS to register with the server.
    pub fn jwks(&self) -> Value {
        let mut jwk = self.jwk.clone();
        jwk["use"] = "sig".into();
        jwk["alg"] = "EdDSA".into();
        jwk["kid"] = self.thumbprint.clone().into();
        json!({"keys": [jwk]})
    }

    fn sign(&self, header: &Value, claims: &Value) -> String {
        let text = format!("{}.{}", b64(header.to_string()), b64(claims.to_string()));
        let signature = self.pair.sign(text.as_bytes());
        format!("{text}.{}", b64(signature))
    }
}

pub struct Settings {
    pub issuer: String,
    pub client_id: String,
    pub key: Key,
    /// Where browsers reach Tycho, without a trailing slash.
    pub public_url: String,
    pub subjects: Vec<String>,
    pub ca_file: Option<std::path::PathBuf>,
}

#[derive(Clone, Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    pushed_authorization_request_endpoint: String,
    jwks_uri: String,
}

struct Pending {
    nonce: String,
    verifier: String,
    browser: Vec<u8>,
    next: String,
    created: i64,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub subject: String,
    pub csrf: String,
    expires: i64,
}

pub struct Oidc {
    settings: Settings,
    agent: Agent,
    /// Lives as long as the process; proves that whoever redeems the code is
    /// the one who asked for it.
    dpop: Key,
    dpop_nonce: Mutex<Option<String>>,
    metadata: Mutex<Option<(i64, Metadata)>>,
    keys: Mutex<Option<(i64, Vec<Value>)>>,
    pending: Mutex<HashMap<String, Pending>>,
    sessions: Mutex<HashMap<Vec<u8>, Session>>,
}

/// Plain HTTP is only for tests and development on the same machine.
fn secure(url: &str) -> bool {
    let local = |rest: &str| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
        name == "127.0.0.1" || name == "localhost"
    };
    url.starts_with("https://") || url.strip_prefix("http://").is_some_and(local)
}

fn agent(ca_file: Option<&Path>) -> Result<Agent> {
    let mut config = Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent("tycho");
    if let Some(path) = ca_file {
        let pem =
            std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let certificates: Vec<Certificate<'static>> = parse_pem(&pem)
            .filter_map(|item| match item {
                Ok(PemItem::Certificate(c)) => Some(c),
                _ => None,
            })
            .collect();
        if certificates.is_empty() {
            return Err(format!("{} contains no certificate", path.display()));
        }
        let roots = RootCerts::new_with_certs(&certificates);
        config = config.tls_config(TlsConfig::builder().root_certs(roots).build());
    }
    Ok(config.build().into())
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

struct Answer {
    status: u16,
    nonce: Option<String>,
    body: Value,
}

fn read(mut response: ureq::http::Response<ureq::Body>) -> Result<Answer> {
    let status = response.status().as_u16();
    let nonce = response.headers().get("dpop-nonce");
    let nonce = nonce.and_then(|v| v.to_str().ok()).map(String::from);
    let reader = response.body_mut().with_config().limit(1 << 20).reader();
    let body = serde_json::from_reader(reader)
        .map_err(|_| format!("the sign-in server sent no valid JSON (HTTP {status})"))?;
    Ok(Answer {
        status,
        nonce,
        body,
    })
}

/// The error code of a failed request, without anything secret.
fn refused(what: &str, answer: &Answer) -> Error {
    let text = |key: &str| {
        answer.body[key]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(200)
            .collect()
    };
    let (code, detail): (String, String) = (text("error"), text("error_description"));
    format!(
        "the sign-in server refused the {what}: HTTP {} {code} {detail}",
        answer.status
    )
    .trim_end()
    .to_string()
}

impl Oidc {
    pub fn new(settings: Settings) -> Result<Oidc> {
        for url in [&settings.issuer, &settings.public_url] {
            if !secure(url) {
                return Err(format!("{url} must start with https://"));
            }
        }
        if settings.subjects.is_empty() {
            return Err("no allowed subjects: set TYCHO_OIDC_SUBJECTS".into());
        }
        Ok(Oidc {
            agent: agent(settings.ca_file.as_deref())?,
            settings,
            dpop: Key::generate().1,
            dpop_nonce: Mutex::default(),
            metadata: Mutex::default(),
            keys: Mutex::default(),
            pending: Mutex::default(),
            sessions: Mutex::default(),
        })
    }

    fn get(&self, url: &str) -> Result<Value> {
        let response = self
            .agent
            .get(url)
            .header("accept", "application/json")
            .call();
        let answer = read(response.map_err(|e| format!("cannot reach the sign-in server: {e}"))?)?;
        if answer.status != 200 {
            return Err(format!(
                "the sign-in server answered HTTP {} for {url}",
                answer.status
            ));
        }
        Ok(answer.body)
    }

    fn metadata(&self) -> Result<Metadata> {
        if let Some((time, metadata)) = &*self.metadata.lock().unwrap()
            && now() - time < METADATA_SECS
        {
            return Ok(metadata.clone());
        }
        let base = self.settings.issuer.trim_end_matches('/');
        let answer = self.get(&format!("{base}/.well-known/openid-configuration"))?;
        let metadata: Metadata = serde_json::from_value(answer)
            .map_err(|e| format!("the sign-in server does not offer FAPI 2.0: {e}"))?;
        if metadata.issuer != self.settings.issuer {
            return Err("the sign-in server names a different issuer than configured".into());
        }
        let endpoints = [
            &metadata.authorization_endpoint,
            &metadata.token_endpoint,
            &metadata.pushed_authorization_request_endpoint,
            &metadata.jwks_uri,
        ];
        if !endpoints.iter().all(|url| secure(url)) {
            return Err("the sign-in server lists an endpoint without https".into());
        }
        *self.metadata.lock().unwrap() = Some((now(), metadata.clone()));
        Ok(metadata)
    }

    fn client_assertion(&self) -> String {
        let id = &self.settings.client_id;
        self.settings.key.sign(
            &json!({"alg": "EdDSA", "typ": "JWT", "kid": self.settings.key.thumbprint}),
            &json!({
                "iss": id, "sub": id, "aud": self.settings.issuer,
                "jti": random(), "iat": now(), "exp": now() + 60,
            }),
        )
    }

    fn dpop_proof(&self, url: &str) -> String {
        let mut claims = json!({"jti": random(), "htm": "POST", "htu": url, "iat": now()});
        if let Some(nonce) = &*self.dpop_nonce.lock().unwrap() {
            claims["nonce"] = nonce.clone().into();
        }
        self.dpop.sign(
            &json!({"typ": "dpop+jwt", "alg": "EdDSA", "jwk": self.dpop.jwk}),
            &claims,
        )
    }

    /// Sends an authenticated form. Repeats it once if the server asks for a
    /// (new) DPoP nonce.
    fn post(&self, url: &str, form: &[(&str, &str)]) -> Result<Answer> {
        let mut repeated = false;
        loop {
            let assertion = self.client_assertion();
            let mut fields = form.to_vec();
            fields.extend([
                ("client_id", self.settings.client_id.as_str()),
                (
                    "client_assertion_type",
                    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                ),
                ("client_assertion", &assertion),
            ]);
            let response = self
                .agent
                .post(url)
                .header("accept", "application/json")
                .header("dpop", self.dpop_proof(url))
                .send_form(fields);
            let answer =
                read(response.map_err(|e| format!("cannot reach the sign-in server: {e}"))?)?;
            if answer.nonce.is_some() {
                self.dpop_nonce.lock().unwrap().clone_from(&answer.nonce);
            }
            let wants_nonce = answer.body["error"] == "use_dpop_nonce" && answer.nonce.is_some();
            if !wants_nonce || repeated {
                return Ok(answer);
            }
            repeated = true;
        }
    }

    pub fn redirect_uri(&self) -> String {
        format!("{}/auth/callback", self.settings.public_url)
    }

    /// Starts signing in. Returns the address to send the browser to and the
    /// secret to keep in its cookie.
    pub fn login(&self, next: &str) -> Result<(String, String)> {
        let metadata = self.metadata()?;
        let (state, nonce, verifier, browser) = (random(), random(), random(), random());
        let challenge = b64(sha256(&verifier));
        let answer = self.post(
            &metadata.pushed_authorization_request_endpoint,
            &[
                ("response_type", "code"),
                ("scope", "openid"),
                ("redirect_uri", &self.redirect_uri()),
                ("state", &state),
                ("nonce", &nonce),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("dpop_jkt", &self.dpop.thumbprint),
            ],
        )?;
        let request_uri = match (answer.status, answer.body["request_uri"].as_str()) {
            (200 | 201, Some(uri)) => uri,
            _ => return Err(refused("sign-in request", &answer)),
        };
        let endpoint = &metadata.authorization_endpoint;
        let url = format!(
            "{endpoint}{}client_id={}&request_uri={}",
            if endpoint.contains('?') { '&' } else { '?' },
            encode(&self.settings.client_id),
            encode(request_uri)
        );
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, p| now() - p.created < LOGIN_SECS);
        if pending.len() >= MAX_PENDING
            && let Some(oldest) = pending.iter().min_by_key(|(_, p)| p.created)
        {
            let oldest = oldest.0.clone();
            pending.remove(&oldest);
        }
        let browser_hash = sha256(&browser);
        let next = next.to_string();
        pending.insert(
            state,
            Pending {
                nonce,
                verifier,
                browser: browser_hash,
                next,
                created: now(),
            },
        );
        Ok((url, browser))
    }

    /// Finishes signing in. Returns the session secret and the page to open.
    pub fn callback(
        &self,
        parameters: &HashMap<String, String>,
        browser: Option<&str>,
    ) -> Result<(String, String)> {
        let get = |name: &str| parameters.get(name).map(String::as_str);
        let state = get("state").ok_or("the answer has no state")?;
        let pending = self.pending.lock().unwrap().remove(state);
        let pending = pending
            .filter(|p| now() - p.created < LOGIN_SECS)
            .ok_or("this sign-in has expired or was already used")?;
        if browser.map(sha256) != Some(pending.browser) {
            return Err("this sign-in was started in another browser".into());
        }
        if get("iss") != Some(&self.settings.issuer) {
            return Err("the answer does not come from the configured sign-in server".into());
        }
        if get("error").is_some() {
            return Err("the sign-in server did not approve the sign-in".into());
        }
        let code = get("code").ok_or("the answer has no code")?;
        let metadata = self.metadata()?;
        let answer = self.post(
            &metadata.token_endpoint,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.redirect_uri()),
                ("code_verifier", &pending.verifier),
            ],
        )?;
        if answer.status != 200 {
            return Err(refused("code", &answer));
        }
        if !answer.body["token_type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("dpop"))
        {
            return Err("the sign-in server did not bind the token to Tycho's key".into());
        }
        let token = answer.body["id_token"]
            .as_str()
            .ok_or("the answer has no ID token")?;
        let subject = self.verify(&metadata, token, &pending.nonce)?;
        if !self.settings.subjects.contains(&subject) {
            // The person needs the value to be added to the list.
            return Err(format!(
                "the account with subject \"{subject}\" may not use Tycho"
            ));
        }
        let secret = random();
        let session = Session {
            subject,
            csrf: random(),
            expires: now() + SESSION_SECS,
        };
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.expires > now());
        if sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = sessions.iter().min_by_key(|(_, s)| s.expires)
        {
            let oldest = oldest.0.clone();
            sessions.remove(&oldest);
        }
        sessions.insert(sha256(&secret), session);
        Ok((secret, pending.next))
    }

    pub fn session(&self, secret: &str) -> Option<Session> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(&sha256(secret))
            .filter(|s| s.expires > now())
            .cloned()
    }

    pub fn logout(&self, secret: &str) {
        self.sessions.lock().unwrap().remove(&sha256(secret));
    }

    fn server_keys(&self, metadata: &Metadata, refresh: bool) -> Result<Vec<Value>> {
        if let Some((time, keys)) = &*self.keys.lock().unwrap() {
            let age = now() - time;
            // An unknown key may be a new one, but do not ask in a tight loop.
            if age < if refresh { 30 } else { METADATA_SECS } {
                return Ok(keys.clone());
            }
        }
        let mut answer = self.get(&metadata.jwks_uri)?;
        let keys: Vec<Value> = serde_json::from_value(answer["keys"].take())
            .map_err(|_| "the sign-in server published no keys")?;
        *self.keys.lock().unwrap() = Some((now(), keys.clone()));
        Ok(keys)
    }

    /// Returns the subject of a valid ID token.
    fn verify(&self, metadata: &Metadata, token: &str, nonce: &str) -> Result<String> {
        let parts: Vec<&str> = token.split('.').collect();
        let [header, claims, signature] = parts[..] else {
            return Err("the ID token is malformed".into());
        };
        let json = |part: &str| -> Result<Value> {
            serde_json::from_slice(&unb64(part)?).map_err(|_| "the ID token is malformed".into())
        };
        let header = json(header)?;
        let signed = &token[..token.len() - signature.len() - 1];
        let signature = unb64(signature)?;
        let algorithm = header["alg"].as_str().unwrap_or("");
        if !["ES256", "PS256", "EdDSA", "Ed25519"].contains(&algorithm) {
            return Err(format!(
                "the ID token uses the algorithm {algorithm:?}, not allowed by FAPI 2.0"
            ));
        }
        let valid = |keys: &[Value]| {
            keys.iter()
                .filter(|k| header["kid"].is_null() || k["kid"] == header["kid"])
                .any(|k| check_signature(k, algorithm, signed.as_bytes(), &signature))
        };
        if !valid(&self.server_keys(metadata, false)?) && !valid(&self.server_keys(metadata, true)?)
        {
            return Err("the ID token has no valid signature".into());
        }

        let claims = json(claims)?;
        let client = self.settings.client_id.as_str();
        let audience_ok = match &claims["aud"] {
            Value::String(aud) => aud == client,
            Value::Array(list) => {
                list.iter().any(|a| a == client) && (list.len() == 1 || claims["azp"] == client)
            }
            _ => false,
        };
        let time = |name: &str| claims[name].as_f64().map(|t| t as i64);
        let problem = if claims["iss"] != self.settings.issuer.as_str() {
            "is from another issuer"
        } else if !audience_ok {
            "is for another client"
        } else if claims["nonce"] != nonce {
            "belongs to another sign-in"
        } else if time("exp").is_none_or(|t| t <= now() - LEEWAY) {
            "has expired"
        } else if time("iat").is_none_or(|t| t > now() + LEEWAY)
            || time("nbf").is_some_and(|t| t > now() + LEEWAY)
        {
            "is not valid yet"
        } else {
            let subject = claims["sub"].as_str().filter(|s| !s.is_empty());
            return subject
                .map(String::from)
                .ok_or("the ID token has no subject".into());
        };
        Err(format!("the ID token {problem}"))
    }
}

fn check_signature(jwk: &Value, algorithm: &str, message: &[u8], signature: &[u8]) -> bool {
    let is = |name: &str, value: &str| jwk[name] == value;
    if is("use", "enc") || !(jwk["alg"].is_null() || is("alg", algorithm)) {
        return false;
    }
    let part = |name: &str| unb64(jwk[name].as_str()?).ok();
    let verified = || match algorithm {
        "ES256" if is("kty", "EC") && is("crv", "P-256") => {
            let point = [vec![4], part("x")?, part("y")?].concat();
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                .verify(message, signature)
                .ok()
        }
        "PS256" if is("kty", "RSA") => {
            let (n, e) = (part("n")?, part("e")?);
            signature::RsaPublicKeyComponents { n, e }
                .verify(&signature::RSA_PSS_2048_8192_SHA256, message, signature)
                .ok()
        }
        "EdDSA" | "Ed25519" if is("kty", "OKP") && is("crv", "Ed25519") => {
            signature::UnparsedPublicKey::new(&signature::ED25519, part("x")?)
                .verify(message, signature)
                .ok()
        }
        _ => None,
    };
    verified().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_match_rfc_7638_form() {
        let (pem, key) = Key::generate();
        let again = Key::from_pem(&pem).unwrap();
        assert_eq!(key.jwks(), again.jwks());
        assert_eq!(key.thumbprint.len(), 43);
        assert!(Key::from_pem("nonsense").is_err());
        let jwk = &key.jwks()["keys"][0];
        assert!(jwk["d"].is_null(), "never publish the private half");
        let token = key.sign(&json!({}), &json!({"a": 1}));
        let (message, signature) = token.rsplit_once('.').unwrap();
        let signature = unb64(signature).unwrap();
        assert!(check_signature(
            jwk,
            "EdDSA",
            message.as_bytes(),
            &signature
        ));
        assert!(!check_signature(
            jwk,
            "PS256",
            message.as_bytes(),
            &signature
        ));
        assert!(!check_signature(jwk, "EdDSA", b"other", &signature));
    }

    /// From `openssl genpkey -algorithm ed25519`, which leaves the public half out.
    #[test]
    fn reads_a_key_without_its_public_half() {
        let der = [&unb64("MC4CAQAwBQYDK2VwBCIEIA").unwrap()[..16], &[7; 32]].concat();
        let key = Key::from_der(&der).unwrap();
        let expected = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        assert_eq!(key.jwk["x"], b64(expected.public_key()));
    }

    /// Made with OpenSSL, since `ring` alone would only agree with itself.
    #[test]
    fn verifies_ps256() {
        let n = "ko9I7QBkWIUB6B7SmXLwFjtph8QbhdoUmCaYGee-bSgoK5GLCuMa38GFfBWwNWJY0xJ7OVoK7cJh\
             p2SIFUB-n7xLKNA87PDWe6rJGGYoWnFE_ElkQI6_Uxq-BtvCN_deDRw8UQflaPa6ry5aQLfrp-iM\
             cAqvWpT9BxrItvSBEMK8g0ERnOYTiD41gfLRNVoO6Az2o2vtG8qctqYuNQdh6tUeHTwPVCGSR9kr\
             pJCFA7WNxmJQnQvScOBHzmpvTBD_RLmHOKFcrKU4q4AKNvsUP_hjwcU5iwpkeYTacHi80Lp_gert\
             8nSHJJ0_VwBhgAnCsJWodqFZO2J0b34RCAwQCQ";
        let signature = "cnt5F2vMfdH-dF5d7LX9u951HkwWyhByvefijIplEneruOJxlKoEn3o_olYUBM77k1Ln7IXz9a6d\
             a6A_svnl63EoKOIJ2M3A2Qjwo1Qd3q8fYh8lHQLObFjQXuPP1pGot5B-NO-Ae1i6J9RgfCmDuenX\
             xv_XAfVknbuQdANYpcHEUyXkJEV5JSn000W91y8PjgsjHyU5DcBsqyt2aqRJYBXwi9SVC_cJ7TMW\
             7O3qp7NoNRlxPcvtB0CRJ2kfpPWBrMKYrW4ZLUAxUeM7zIhl9jYRnCzx1N5AtuBS-CdlgKcPqStv\
             G5aE2DCtZaeYT08DMjVrjygp0vrZq4UsLwlW0A";
        let signature = unb64(signature).unwrap();
        let jwk = json!({"kty": "RSA", "n": n, "e": "AQAB"});
        assert!(check_signature(
            &jwk,
            "PS256",
            b"tycho test message",
            &signature
        ));
        assert!(!check_signature(
            &jwk,
            "PS256",
            b"tycho test massage",
            &signature
        ));
        assert!(!check_signature(
            &jwk,
            "ES256",
            b"tycho test message",
            &signature
        ));
        let jwk = json!({"kty": "RSA", "n": n, "e": "AQAB", "alg": "RS256"});
        assert!(!check_signature(
            &jwk,
            "PS256",
            b"tycho test message",
            &signature
        ));
    }

    #[test]
    fn only_local_addresses_may_use_http() {
        for url in [
            "https://a.example",
            "http://localhost:80/x",
            "http://127.0.0.1:1",
        ] {
            assert!(secure(url), "{url}");
        }
        for url in [
            "http://a.example",
            "http://localhost.evil.example",
            "ftp://localhost",
            "http://127.0.0.1.evil.example/",
            "http://evil.example?localhost",
        ] {
            assert!(!secure(url), "{url}");
        }
    }
}
