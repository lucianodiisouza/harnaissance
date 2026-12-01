//! The executable definition of done: shell commands that must all pass.

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::compress::compress;

#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    pub command: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u128,
    /// Compressed stdout+stderr. Empty when the check passed.
    pub errors: String,
}

/// Runs each command with `sh -c` in `dir`, stopping at the first failure.
pub fn run_all(dir: &Path, commands: &[String]) -> Result<Vec<CheckResult>> {
    let mut results = Vec::new();
    for cmd in commands {
        let r = run_one(dir, cmd)?;
        let ok = r.ok;
        results.push(r);
        if !ok {
            break;
        }
    }
    Ok(results)
}

pub fn run_one(dir: &Path, command: &str) -> Result<CheckResult> {
    let start = Instant::now();
    let out = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .env("CARGO_TERM_COLOR", "never")
        .env("NO_COLOR", "1")
        .output()
        .with_context(|| format!("failed to start check `{command}`"))?;
    let ok = out.status.success();
    let errors = if ok {
        String::new()
    } else {
        let mut all = String::from_utf8_lossy(&out.stdout).into_owned();
        all.push_str(&String::from_utf8_lossy(&out.stderr));
        compress(&all)
    };
    Ok(CheckResult {
        command: command.to_string(),
        ok,
        exit_code: out.status.code(),
        duration_ms: start.elapsed().as_millis(),
        errors,
    })
}

/// Runs each fix command in `dir`, all of them, whatever their outcome.
pub fn run_fixes(dir: &Path, commands: &[String]) -> Result<Vec<CheckResult>> {
    commands.iter().map(|c| run_one(dir, c)).collect()
}

/// The feedback sent back to the agent after a failed attempt.
pub fn feedback(results: &[CheckResult]) -> String {
    results
        .iter()
        .filter(|r| !r.ok)
        .map(|r| format!("$ {}\n{}", r.command, r.errors))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_at_first_failure_and_compresses() {
        let d = tempfile::tempdir().unwrap();
        let cmds = vec![
            "true".to_string(),
            "echo 'error: boom' >&2; exit 2".to_string(),
            "touch never".to_string(),
        ];
        let rs = run_all(d.path(), &cmds).unwrap();
        assert_eq!(rs.len(), 2);
        assert!(rs[0].ok && rs[0].errors.is_empty());
        assert!(!rs[1].ok);
        assert_eq!(rs[1].exit_code, Some(2));
        assert_eq!(rs[1].errors, "error: boom\n");
        assert!(!d.path().join("never").exists());
        assert_eq!(
            feedback(&rs),
            "$ echo 'error: boom' >&2; exit 2\nerror: boom\n"
        );
    }

    #[test]
    fn fixes_all_run_even_after_a_failure() {
        let d = tempfile::tempdir().unwrap();
        let cmds = vec!["exit 1".to_string(), "touch fixed".to_string()];
        let rs = run_fixes(d.path(), &cmds).unwrap();
        assert_eq!(rs.len(), 2);
        assert!(!rs[0].ok && rs[1].ok);
        assert!(d.path().join("fixed").exists());
    }

    #[test]
    fn runs_in_given_dir() {
        let d = tempfile::tempdir().unwrap();
        let rs = run_all(d.path(), &["touch here".to_string()]).unwrap();
        assert!(rs[0].ok);
        assert!(d.path().join("here").exists());
    }
}
