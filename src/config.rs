//! Settings from environment variables.

use crate::github::Client;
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
