//! `harn.toml`: per-repo settings. Every field has a default, so the file is optional.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

pub const FILE_NAME: &str = "harn.toml";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Shell commands that must all succeed for a step to count as done.
    pub checks: Vec<String>,
    /// Shell commands run before the checks on every attempt, such as a
    /// formatter, so the agent never spends turns on what a tool can fix.
    /// Their failures are ignored; the checks decide.
    pub fixes: Vec<String>,
    /// How many times the agent may try before the run gives up.
    pub max_attempts: u32,
    pub agent: AgentConfig,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// The agent CLI. It must already be installed and logged in by the user.
    pub command: String,
    /// Passed as `--model` when set.
    pub model: Option<String>,
    /// Passed as `--permission-mode`.
    pub permission_mode: String,
    /// Passed as `--allowedTools`.
    pub allowed_tools: Vec<String>,
    /// Extra arguments appended as-is.
    pub extra_args: Vec<String>,
    /// When harn itself runs inside a Claude Code session, the parent's
    /// `CLAUDECODE` and `CLAUDE*` variables are removed from the agent's
    /// environment. Names listed here are kept anyway.
    pub keep_env: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            checks: vec![
                "cargo build".into(),
                "cargo clippy -- -D warnings".into(),
                "cargo test".into(),
            ],
            fixes: vec!["cargo fmt".into()],
            max_attempts: 3,
            agent: AgentConfig::default(),
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            command: "claude".into(),
            model: None,
            permission_mode: "acceptEdits".into(),
            allowed_tools: vec![
                "Bash(cargo *)".into(),
                "Bash(git status *)".into(),
                "Bash(git diff *)".into(),
            ],
            extra_args: Vec::new(),
            keep_env: Vec::new(),
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text).context("invalid harn.toml")?;
        anyhow::ensure!(config.max_attempts >= 1, "max_attempts must be at least 1");
        Ok(config)
    }

    /// Reads `harn.toml` from `dir`, or returns the defaults if it does not exist.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| path.display().to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn defaults_are_cargo_checks_and_three_attempts() {
        let c = Config::default();
        assert_eq!(c.max_attempts, 3);
        assert_eq!(c.checks[1], "cargo clippy -- -D warnings");
        assert_eq!(c.fixes, vec!["cargo fmt"]);
        assert_eq!(c.agent.command, "claude");
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = Config::parse("checks = [\"make test\"]\n[agent]\nmodel = \"sonnet\"\n").unwrap();
        assert_eq!(c.checks, vec!["make test"]);
        assert_eq!(c.max_attempts, 3);
        assert_eq!(c.agent.model.as_deref(), Some("sonnet"));
        assert_eq!(c.agent.command, "claude");
    }

    #[test]
    fn rejects_unknown_keys_and_zero_attempts() {
        assert!(Config::parse("chekcs = []").is_err());
        assert!(Config::parse("max_attempts = 0").is_err());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = std::env::temp_dir().join("harn-config-missing");
        assert_eq!(Config::load(&dir).unwrap(), Config::default());
    }
}
