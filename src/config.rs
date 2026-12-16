//! Optional user config at `<config dir>/agent-usage/config.toml`.
//!
//! ```toml
//! # Extra Claude Code config folders (one per account). ~/.claude and ~/.claude-* are found automatically.
//! claude_dirs = ["C:/Users/me/.claude-work"]
//! # Antigravity is read with `agy -p /usage` (no model turn). Set to false to skip it.
//! antigravity = false
//! # Seconds between Antigravity reads (default 60, minimum 30).
//! antigravity_secs = 60
//! # Seconds between automatic refreshes.
//! refresh_secs = 20
//! # Local port of the read-only snapshot for the phone app (127.0.0.1 only). Off unless set.
//! share_port = 47321
//! ```

use crate::providers::antigravity::{DEFAULT_INTERVAL_SECS, MIN_INTERVAL_SECS};
use serde::Deserialize;
use std::path::PathBuf;

fn de_antigravity_secs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    Ok(toml::Value::deserialize(d)
        .ok()
        .and_then(|v| v.as_integer())
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(DEFAULT_INTERVAL_SECS))
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    pub claude_dirs: Vec<PathBuf>,
    pub antigravity: bool,
    #[serde(deserialize_with = "de_antigravity_secs")]
    pub antigravity_secs: u64,
    pub refresh_secs: u64,
    pub share_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            claude_dirs: Vec::new(),
            antigravity: true,
            antigravity_secs: DEFAULT_INTERVAL_SECS,
            refresh_secs: 20,
            share_port: 0,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("agent-usage").join("config.toml"))
    }

    pub fn parse(text: &str) -> Self {
        let mut cfg: Self = toml::from_str(text).unwrap_or_else(|_| {
            eprintln!("config.toml inválido; usando os padrões");
            Self::default()
        });
        cfg.antigravity_secs = cfg.antigravity_secs.max(MIN_INTERVAL_SECS);
        cfg
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match crate::providers::read_small(&path) {
            // The error text can quote the file, so it is not printed.
            Some(text) => Self::parse(&text),
            None => Self::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_secs_defaults_clamps_and_handles_broken_values() {
        assert_eq!(Config::default().antigravity_secs, 60);
        assert_eq!(Config::parse("").antigravity_secs, 60);
        assert_eq!(Config::parse("antigravity_secs = 30").antigravity_secs, 30);
        assert_eq!(Config::parse("antigravity_secs = 10").antigravity_secs, 30);
        assert_eq!(Config::parse("antigravity_secs = 0").antigravity_secs, 30);
        assert_eq!(
            Config::parse("antigravity_secs = 120").antigravity_secs,
            120
        );

        let bad_type = Config::parse("antigravity_secs = \"fast\"\nshare_port = 47321");
        assert_eq!(bad_type.antigravity_secs, 60);
        assert_eq!(bad_type.share_port, 47321);

        assert_eq!(Config::parse("antigravity_secs = -5").antigravity_secs, 60);
        assert_eq!(
            Config::parse("antigravity_secs = 45.5").antigravity_secs,
            60
        );
        assert_eq!(Config::parse("antigravity_secs = [").antigravity_secs, 60);
    }
}
