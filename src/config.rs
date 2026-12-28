//! Settings from environment variables.

use crate::github::Client;
use crate::oidc::{Key, Oidc, Settings};
use std::path::PathBuf;
use std::time::Duration;

/// How to reach GitHub. The token file is read again for every collection, so
/// a replaced Kubernetes secret takes effect without a restart.
#[derive(Clone, Debug)]
pub struct Github {
    pub base: String,
    pub token: Option<String>,
    pub token_file: Option<PathBuf>,
    pub unit: Duration,
    /// Off for tokens without "Administration: read".
    pub traffic: bool,
}

pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Github {
    pub fn from_env() -> Github {
        Github {
            base: var("TYCHO_GITHUB_API").unwrap_or_else(|| "https://api.github.com".into()),
            token: var("TYCHO_GITHUB_TOKEN"),
            token_file: var("TYCHO_GITHUB_TOKEN_FILE").map(Into::into),
            unit: Duration::from_secs(1),
            traffic: var("TYCHO_TRAFFIC").as_deref() != Some("off"),
        }
    }

    pub fn client(&self) -> Result<Client, String> {
        let token = match &self.token_file {
            Some(path) => Some(
                std::fs::read_to_string(path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?
                    .trim()
                    .to_string(),
            ),
            None => self.token.clone(),
        };
        // GraphQL does not answer without a token.
        let token = token
            .filter(|t| !t.is_empty())
            .ok_or("no GitHub token: set TYCHO_GITHUB_TOKEN_FILE or TYCHO_GITHUB_TOKEN")?;
        Ok(Client::new(&self.base, Some(token), self.unit))
    }
}

pub fn data_dir() -> PathBuf {
    var("TYCHO_DATA").unwrap_or_else(|| "/data".into()).into()
}

/// Sign-in settings. `None` means that `TYCHO_AUTH=none` was set on purpose.
pub fn oidc_from_env() -> Result<Option<Oidc>, String> {
    match var("TYCHO_AUTH").as_deref() {
        Some("none") => return Ok(None),
        None | Some("oidc") => {}
        Some(other) => return Err(format!("TYCHO_AUTH must be oidc or none, not {other:?}")),
    }
    let need = |name: &str| var(name).ok_or(format!("{name} is not set"));
    let key_file = need("TYCHO_OIDC_KEY_FILE")?;
    let pem =
        std::fs::read_to_string(&key_file).map_err(|e| format!("cannot read {key_file}: {e}"))?;
    let subjects = need("TYCHO_OIDC_SUBJECTS")?;
    Oidc::new(Settings {
        issuer: need("TYCHO_OIDC_ISSUER")?,
        client_id: need("TYCHO_OIDC_CLIENT_ID")?,
        key: Key::from_pem(&pem)?,
        public_url: need("TYCHO_PUBLIC_URL")?.trim_end_matches('/').to_string(),
        subjects: subjects
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        ca_file: var("TYCHO_CA_FILE").map(Into::into),
    })
    .map(Some)
}
