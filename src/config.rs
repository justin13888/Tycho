//! Settings from environment variables.

use crate::github::{Client, Clients};
use crate::oidc::{Key, Oidc, Settings};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How to reach GitHub. The token file is read again for every collection, so
/// a replaced Kubernetes secret takes effect without a restart.
#[derive(Clone, Debug)]
pub struct Github {
    pub base: String,
    pub token: Option<String>,
    pub token_file: Option<PathBuf>,
    /// Token files for the repositories of single owners, by lowercase name.
    /// A fine-grained token covers one user or organisation only.
    pub owner_token_files: BTreeMap<String, PathBuf>,
    pub unit: Duration,
    /// Off for tokens without "Administration: read".
    pub traffic: bool,
}

pub fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn read_token(path: &Path) -> Result<String, String> {
    let token = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    match token.trim() {
        "" => Err(format!("{} is empty", path.display())),
        token => Ok(token.to_string()),
    }
}

/// Reads `owner=/path,other=/path`.
fn owner_files(list: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    let entries = list.split(',').map(str::trim).filter(|e| !e.is_empty());
    entries
        .map(|entry| match entry.split_once('=') {
            Some((owner, path)) if !owner.trim().is_empty() && !path.trim().is_empty() => {
                Ok((owner.trim().to_lowercase(), path.trim().into()))
            }
            _ => Err(format!(
                "TYCHO_GITHUB_OWNER_TOKEN_FILES: {entry:?} is not owner=/path"
            )),
        })
        .collect()
}

impl Github {
    pub fn from_env() -> Result<Github, String> {
        Ok(Github {
            base: var("TYCHO_GITHUB_API").unwrap_or_else(|| "https://api.github.com".into()),
            token: var("TYCHO_GITHUB_TOKEN"),
            token_file: var("TYCHO_GITHUB_TOKEN_FILE").map(Into::into),
            owner_token_files: owner_files(
                &var("TYCHO_GITHUB_OWNER_TOKEN_FILES").unwrap_or_default(),
            )?,
            unit: Duration::from_secs(1),
            traffic: var("TYCHO_TRAFFIC").as_deref() != Some("off"),
        })
    }

    /// The clients for one collection, and what is wrong with owners' tokens.
    /// Those owners fall back to the main token, which still sees public data.
    pub fn clients(&self) -> Result<(Clients, Vec<String>), String> {
        let token = match &self.token_file {
            Some(path) => read_token(path)?,
            // GraphQL does not answer without a token.
            None => self
                .token
                .clone()
                .ok_or("no GitHub token: set TYCHO_GITHUB_TOKEN_FILE or TYCHO_GITHUB_TOKEN")?,
        };
        let client = |token| Client::new(&self.base, Some(token), self.unit);
        let mut clients = Clients::new(client(token));
        let mut problems = Vec::new();
        for (owner, path) in &self.owner_token_files {
            match read_token(path) {
                Ok(token) => clients.add(owner, client(token)),
                Err(e) => problems.push(format!("{owner}: {e}")),
            }
        }
        Ok((clients, problems))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_token_files_are_parsed_strictly() {
        let files = owner_files(" Org=/s/org , me=/s/me,").unwrap();
        let expected = [("me", "/s/me"), ("org", "/s/org")];
        assert_eq!(files, expected.map(|(o, p)| (o.into(), p.into())).into());
        assert!(owner_files("").unwrap().is_empty());
        for bad in ["org", "=/s/org", "org="] {
            assert!(owner_files(bad).is_err(), "{bad}");
        }
    }
}
