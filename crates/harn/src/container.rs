//! A card's container: with `[env]` set, the agent CLI and the checks run
//! through `docker exec` in one container per card, with the card's worktree
//! mounted at the same path. Without `[env]` nothing here is called.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::config::EnvConfig;

/// A running container for one card.
#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub name: String,
    /// Where commands run inside the container (the worktree path).
    pub workdir: PathBuf,
}

/// Ok when the `docker` CLI can reach a daemon, else why not.
pub fn available() -> Result<()> {
    let out = Command::new("docker")
        .args(["version", "--format", "{{.Server.Version}}"])
        .stdin(Stdio::null())
        .output()
        .context("failed to start `docker`; is it installed and on PATH?")?;
    if !out.status.success() {
        bail!(
            "docker is not available: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The docker name for a branch: letters, digits and dashes only.
pub fn name_for(branch: &str) -> String {
    let safe: String = branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("harn-{safe}")
}

/// Starts the card's container (replacing a leftover one of the same name,
/// as after a usage-limit pause) with `workdir` mounted at the same path.
pub fn start(env: &EnvConfig, name: &str, workdir: &Path) -> Result<Container> {
    let _ = Command::new("docker")
        .args(["rm", "-f", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let wd = workdir.display().to_string();
    let out = Command::new("docker")
        .args(["run", "-d", "--name", name, "-v"])
        .arg(format!("{wd}:{wd}"))
        .args(["-w", &wd, &env.image, "sleep", "infinity"])
        .stdin(Stdio::null())
        .output()
        .context("failed to start `docker`; is it installed and on PATH?")?;
    if !out.status.success() {
        bail!(
            "could not start container from `{}`: {}",
            env.image,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(Container {
        name: name.to_string(),
        workdir: workdir.to_path_buf(),
    })
}

/// The `docker` arguments that run `program args...` in the container, in
/// its workdir, with `envs` set.
pub fn exec_args(
    c: &Container,
    envs: &[(String, String)],
    program: &str,
    args: &[String],
) -> Vec<String> {
    let mut a: Vec<String> = vec!["exec".into(), "-w".into(), c.workdir.display().to_string()];
    for (k, v) in envs {
        a.extend(["-e".into(), format!("{k}={v}")]);
    }
    a.push(c.name.clone());
    a.push(program.into());
    a.extend(args.iter().cloned());
    a
}

/// Removes the container, running or not. Errors are ignored: it may be gone.
pub fn stop(c: &Container) {
    let _ = Command::new("docker")
        .args(["rm", "-f", &c.name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_args_put_workdir_env_name_then_the_command() {
        let c = Container {
            name: "harn-x".into(),
            workdir: "/w/x".into(),
        };
        let a = exec_args(
            &c,
            &[("A".into(), "1".into())],
            "sh",
            &["-c".into(), "true".into()],
        );
        assert_eq!(
            a,
            ["exec", "-w", "/w/x", "-e", "A=1", "harn-x", "sh", "-c", "true"]
        );
    }

    #[test]
    fn names_are_docker_safe() {
        assert_eq!(name_for("harn/my task"), "harn-harn-my-task");
    }
}
