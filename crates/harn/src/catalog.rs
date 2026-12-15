//! Which agent CLIs are usable on this machine and what each can do.
//! Detection only runs `--version` and a status subcommand: it never starts
//! an agent session or makes a paid call, and never reads credential files.

use crate::config::{AgentKind, CatalogConfig, EFFORT_LEVELS};
use serde::Serialize;
use std::ffi::OsStr;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(3);

/// How effort is set for an adapter.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EffortInfo {
    pub levels: Vec<String>,
    /// The flag used, with `<level>` standing for the value.
    pub flag: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub kind: AgentKind,
    pub command: String,
    /// The binary is on PATH.
    pub found: bool,
    pub version: Option<String>,
    /// `None` when the CLI cannot tell without side effects.
    pub logged_in: Option<bool>,
    pub models: Vec<String>,
    /// `None`: effort is not supported.
    pub effort: Option<EffortInfo>,
}

fn default_models(kind: AgentKind) -> Vec<String> {
    let list: &[&str] = match kind {
        AgentKind::Claude => &["sonnet", "opus", "haiku", "fable"],
        AgentKind::Codex => &["gpt-5-codex", "gpt-5"],
        // agy has no documented model list: set one with `[catalog.agy]`.
        AgentKind::Agy => &[],
        // Amp picks its model in its own selector: set a list with `[catalog.amp]`.
        AgentKind::Amp => &[],
        // Names the CLI accepts for `--model`; `[catalog.cursor]` replaces them.
        AgentKind::Cursor => &["auto", "sonnet-4.5", "gpt-5"],
    };
    list.iter().map(|s| s.to_string()).collect()
}

fn effort_info(kind: AgentKind) -> Option<EffortInfo> {
    let flag = match kind {
        AgentKind::Claude => "--effort <level>",
        AgentKind::Codex => "-c model_reasoning_effort=\"<level>\"",
        // cursor-agent has no effort flag.
        AgentKind::Agy | AgentKind::Amp | AgentKind::Cursor => return None,
    };
    Some(EffortInfo {
        levels: EFFORT_LEVELS.iter().map(|s| s.to_string()).collect(),
        flag: flag.into(),
    })
}

/// The status subcommand that reports login without side effects, if the CLI has one.
fn status_args(kind: AgentKind) -> Option<&'static [&'static str]> {
    match kind {
        AgentKind::Claude => Some(&["auth", "status"]),
        AgentKind::Codex => Some(&["login", "status"]),
        // Run with no arguments, agy starts a session: never probe it.
        // No documented status subcommand: login stays unknown.
        AgentKind::Agy | AgentKind::Amp => None,
        AgentKind::Cursor => Some(&["status"]),
    }
}

fn find_in(command: &str, path: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: &PathBuf| {
        p.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if command.contains('/') {
        let p = PathBuf::from(command);
        return ok(&p).then_some(p);
    }
    std::env::split_paths(path)
        .map(|d| d.join(command))
        .find(ok)
}

/// Runs `program args` with a timeout; `(exit ok, stdout)`, or `None` when it
/// cannot start or does not finish in time.
fn capture(program: &PathBuf, args: &[&str]) -> Option<(bool, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait().ok()? {
            Some(s) => break s,
            None if start.elapsed() >= TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some((status.success(), out))
}

/// The catalog entry for `kind` run as `command`, looked up on the process's PATH.
pub fn detect(kind: AgentKind, command: &str) -> Entry {
    detect_with(kind, command, &CatalogConfig::default())
}

/// Like [`detect`], with the `[catalog]` overrides from harn.toml applied.
pub fn detect_with(kind: AgentKind, command: &str, overrides: &CatalogConfig) -> Entry {
    let path = std::env::var_os("PATH").unwrap_or_default();
    detect_in(kind, command, &path, overrides)
}

fn detect_in(kind: AgentKind, command: &str, path: &OsStr, overrides: &CatalogConfig) -> Entry {
    let bin = find_in(command, path);
    let version = bin
        .as_ref()
        .and_then(|b| capture(b, &["--version"]))
        .and_then(|(_, out)| out.lines().next().map(|l| l.trim().to_string()))
        .filter(|v| !v.is_empty());
    let logged_in = bin
        .as_ref()
        .and_then(|b| capture(b, status_args(kind)?))
        .map(|(ok, _)| ok);
    Entry {
        kind,
        command: command.into(),
        found: bin.is_some(),
        version,
        logged_in,
        models: overrides
            .models(kind)
            .map(|m| m.to_vec())
            .unwrap_or_else(|| default_models(kind)),
        effort: effort_info(kind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A directory holding a fake CLI script named `name`.
    fn fake(name: &str, script: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    const CLI: &str = r#"case "$1" in
  --version) echo "fakecli 1.2.3" ;;
  auth) exit 0 ;;
  *) exit 1 ;;
esac"#;

    #[test]
    fn a_cli_on_path_reports_version_login_models_and_effort() {
        let dir = fake("claude", CLI);
        let e = detect_in(
            AgentKind::Claude,
            "claude",
            dir.path().as_os_str(),
            &CatalogConfig::default(),
        );
        assert!(e.found);
        assert_eq!(e.version.as_deref(), Some("fakecli 1.2.3"));
        assert_eq!(e.logged_in, Some(true));
        assert!(e.models.contains(&"sonnet".to_string()));
        assert_eq!(e.effort.unwrap().levels, ["low", "medium", "high"]);
    }

    #[test]
    fn cursor_has_models_a_status_command_and_no_effort() {
        let dir = fake(
            "cursor-agent",
            "case \"$1\" in --version) echo c1 ;; status) exit 0 ;; *) exit 1 ;; esac",
        );
        let e = detect_in(
            AgentKind::Cursor,
            "cursor-agent",
            dir.path().as_os_str(),
            &CatalogConfig::default(),
        );
        assert!(e.found && !e.models.is_empty());
        assert_eq!(e.version.as_deref(), Some("c1"));
        assert_eq!(e.logged_in, Some(true));
        assert!(e.effort.is_none());
    }

    #[test]
    fn a_missing_cli_is_not_found_and_nothing_is_run() {
        let dir = tempfile::tempdir().unwrap();
        let e = detect_in(
            AgentKind::Codex,
            "codex",
            dir.path().as_os_str(),
            &CatalogConfig::default(),
        );
        assert!(!e.found);
        assert_eq!(e.version, None);
        assert_eq!(e.logged_in, None);
    }

    #[test]
    fn a_cli_whose_status_fails_is_not_logged_in() {
        let dir = fake(
            "claude",
            "case \"$1\" in --version) echo v9 ;; *) exit 1 ;; esac",
        );
        let e = detect_in(
            AgentKind::Claude,
            "claude",
            dir.path().as_os_str(),
            &CatalogConfig::default(),
        );
        assert_eq!(e.version.as_deref(), Some("v9"));
        assert_eq!(e.logged_in, Some(false));
    }

    #[test]
    fn amp_is_not_found_off_path_and_lists_default_models() {
        let dir = tempfile::tempdir().unwrap();
        let e = detect_in(
            AgentKind::Amp,
            "amp",
            dir.path().as_os_str(),
            &CatalogConfig::default(),
        );
        assert!(!e.found);
        assert_eq!(e.logged_in, None);
        assert!(e.models.is_empty());
        assert!(e.effort.is_none());
    }

    #[test]
    fn a_config_override_replaces_the_models() {
        let dir = fake("codex", CLI);
        let cfg = crate::config::Config::parse("[catalog.codex]\nmodels = [\"x1\"]\n").unwrap();
        let e = detect_in(
            AgentKind::Codex,
            "codex",
            dir.path().as_os_str(),
            &cfg.catalog,
        );
        assert_eq!(e.models, ["x1"]);
        let c = detect_in(
            AgentKind::Claude,
            "claude",
            dir.path().as_os_str(),
            &cfg.catalog,
        );
        assert!(c.models.contains(&"opus".to_string()));
    }
}
