//! The executable definition of done: shell commands that must all pass.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::agent::{kill_tree, own_group, Cancel};
use crate::compress::compress;
use crate::container::{self, Container};

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct CheckResult {
    pub command: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u128,
    /// Compressed stdout+stderr. Empty when the check passed.
    pub errors: String,
}

/// The environment every check runs with.
const CHECK_ENV: [(&str, &str); 2] = [("CARGO_TERM_COLOR", "never"), ("NO_COLOR", "1")];

/// The program and arguments that run `command`: `sh -c` on the host, or the
/// same through `docker exec` in `container`.
fn check_command(command: &str, container: Option<&Container>) -> (String, Vec<String>) {
    let sh_args = vec!["-c".to_string(), command.to_string()];
    match container {
        None => ("sh".into(), sh_args),
        Some(c) => {
            let envs: Vec<(String, String)> = CHECK_ENV
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            (
                "docker".into(),
                container::exec_args(c, &envs, "sh", &sh_args),
            )
        }
    }
}

/// Runs each command with `sh -c` in `dir`, stopping at the first failure.
/// With `container` (the card's, when `[env]` is set) they run through
/// `docker exec` instead; a verify step can pass its own container here.
pub fn run_all(
    dir: &Path,
    commands: &[String],
    container: Option<&Container>,
) -> Result<Vec<CheckResult>> {
    run_all_cancel(dir, commands, container, None)
}

/// [`run_all`] that also stops, killing the running check's process group,
/// once `cancel` is set.
pub fn run_all_cancel(
    dir: &Path,
    commands: &[String],
    container: Option<&Container>,
    cancel: Option<&Cancel>,
) -> Result<Vec<CheckResult>> {
    let mut results = Vec::new();
    for cmd in commands {
        let r = run_one_cancel(dir, cmd, container, cancel)?;
        let ok = r.ok;
        results.push(r);
        if !ok || cancel.is_some_and(Cancel::is_set) {
            break;
        }
    }
    Ok(results)
}

pub fn run_one(dir: &Path, command: &str, container: Option<&Container>) -> Result<CheckResult> {
    run_one_cancel(dir, command, container, None)
}

fn drain<R: Read + Send + 'static>(r: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = r {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

/// [`run_one`] that kills the check's process group once `cancel` is set.
pub fn run_one_cancel(
    dir: &Path,
    command: &str,
    container: Option<&Container>,
    cancel: Option<&Cancel>,
) -> Result<CheckResult> {
    let start = Instant::now();
    let (program, args) = check_command(command, container);
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .current_dir(dir)
        .envs(CHECK_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cancel.is_some() {
        own_group(&mut cmd);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to start check `{command}`"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if cancel.is_some_and(Cancel::is_set) {
            kill_tree(&mut child, true);
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    };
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
pub fn run_fixes(
    dir: &Path,
    commands: &[String],
    container: Option<&Container>,
) -> Result<Vec<CheckResult>> {
    commands
        .iter()
        .map(|c| run_one(dir, c, container))
        .collect()
}

/// The shell's exit code for a command it could not find.
const NOT_FOUND: i32 = 127;

/// The program a failed check could not find (exit 127) and that check's
/// command: `("cargo", "cargo fmt --check")`.
pub fn missing_program(results: &[CheckResult]) -> Option<(String, String)> {
    let r = results
        .iter()
        .find(|r| !r.ok && r.exit_code == Some(NOT_FOUND))?;
    // sh: cargo: command not found · sh: 1: cargo: not found (dash)
    let named = r.errors.lines().find_map(|l| {
        let l = l.trim();
        let head = l
            .strip_suffix(": command not found")
            .or_else(|| l.strip_suffix(": not found"))?;
        head.rsplit(": ")
            .next()
            .map(str::trim)
            .filter(|n| !n.is_empty())
    });
    let name = named.or_else(|| r.command.split_whitespace().next())?;
    Some((name.to_string(), r.command.clone()))
}

/// "check command not found: cargo" when a check failed because a program it
/// runs is missing. That is the machine's setup, not the agent's work, so no
/// further attempt can fix it.
pub fn missing_command(results: &[CheckResult]) -> Option<String> {
    let (name, command) = missing_program(results)?;
    Some(format!(
        "check command not found: {name}. The server's PATH doesn't have it (`{command}` exited 127). Install it or start harn with it on PATH, then retry."
    ))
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
        let rs = run_all(d.path(), &cmds, None).unwrap();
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
        let rs = run_fixes(d.path(), &cmds, None).unwrap();
        assert_eq!(rs.len(), 2);
        assert!(!rs[0].ok && rs[1].ok);
        assert!(d.path().join("fixed").exists());
    }

    #[test]
    fn runs_in_given_dir() {
        let d = tempfile::tempdir().unwrap();
        let rs = run_all(d.path(), &["touch here".to_string()], None).unwrap();
        assert!(rs[0].ok);
        assert!(d.path().join("here").exists());
    }

    #[test]
    fn a_missing_program_is_named() {
        let d = tempfile::tempdir().unwrap();
        let rs = run_all(
            d.path(),
            &["true".into(), "harn-no-such-tool --check".into()],
            None,
        )
        .unwrap();
        assert_eq!(rs[1].exit_code, Some(127));
        let msg = missing_command(&rs).unwrap();
        assert!(
            msg.starts_with("check command not found: harn-no-such-tool."),
            "{msg}"
        );

        let rs = run_all(d.path(), &["exit 1".into()], None).unwrap();
        assert_eq!(missing_command(&rs), None);
    }

    #[test]
    fn the_command_line_is_sh_or_docker_exec() {
        assert_eq!(
            check_command("cargo test", None),
            (
                "sh".to_string(),
                vec!["-c".to_string(), "cargo test".to_string()]
            )
        );
        let c = Container {
            name: "harn-x".into(),
            workdir: "/w/x".into(),
            ..Default::default()
        };
        let (program, args) = check_command("cargo test", Some(&c));
        assert_eq!(program, "docker");
        assert_eq!(
            args,
            [
                "exec",
                "-w",
                "/w/x",
                "-e",
                "CARGO_TERM_COLOR=never",
                "-e",
                "NO_COLOR=1",
                "harn-x",
                "sh",
                "-c",
                "cargo test"
            ]
        );
    }

    #[test]
    fn a_missing_program_in_a_container_is_still_named() {
        // The exec exit code is the shell's 127, with its message.
        let r = CheckResult {
            command: "harn-no-such-tool".into(),
            ok: false,
            exit_code: Some(127),
            duration_ms: 0,
            errors: "sh: 1: harn-no-such-tool: not found\n".into(),
        };
        assert_eq!(
            missing_program(&[r]).map(|m| m.0),
            Some("harn-no-such-tool".to_string())
        );
    }
}
