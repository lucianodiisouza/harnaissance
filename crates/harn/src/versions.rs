//! A versioned install of harn under `<home>/bin/<version>/`, with
//! `current`/`previous` symlinks picking which one `harn serve` runs.
//!
//! [`build_and_swap`] only repoints `current` once a freshly built version
//! has passed the project's checks and its reference eval, so a merge with a
//! broken build or a failing check can never take the running service down
//! with it. [`rollback`] swaps `current` back to `previous` by hand.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::checks::CheckResult;
use crate::eval::EvalSummary;
use crate::run::Status;

/// What was built and should be installed on success: the `harn` binary,
/// plus the web app's build output when the checkout builds its own.
pub struct Artifact {
    pub binary: PathBuf,
    pub web_dist: Option<PathBuf>,
}

/// The outcome of a gated build: the version now running, or why the
/// current install was left untouched.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Swapped { version: String },
    Skipped { reason: String },
}

pub fn versions_dir(home: &Path) -> PathBuf {
    home.join("bin")
}

/// Where `version` would be (or is) installed.
pub fn install_dir(home: &Path, version: &str) -> PathBuf {
    versions_dir(home).join(version)
}

/// The version `current` points at, if any.
pub fn current_version(home: &Path) -> Option<String> {
    read_link_name(&versions_dir(home).join("current"))
}

/// The version `previous` points at, if any.
pub fn previous_version(home: &Path) -> Option<String> {
    read_link_name(&versions_dir(home).join("previous"))
}

fn read_link_name(link: &Path) -> Option<String> {
    let target = std::fs::read_link(link).ok()?;
    target.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Builds `version`, runs the project's checks and its reference eval, and
/// only on all three succeeding installs the artifact under
/// `<home>/bin/<version>/` and atomically repoints `current` (the old
/// `current` becomes `previous`). On any failure `current`/`previous` and
/// the running process are left untouched; the returned [`Outcome::Skipped`]
/// names which gate failed.
///
/// `build`, `run_checks` and `run_eval` are injected so this can be unit
/// tested without a real `cargo build` or agent run; production code wires
/// them to an actual build step, [`crate::checks::run_all`] and
/// [`crate::eval::run_suite`].
pub fn build_and_swap(
    home: &Path,
    version: &str,
    mut build: impl FnMut() -> Result<Artifact>,
    mut run_checks: impl FnMut() -> Result<Vec<CheckResult>>,
    mut run_eval: impl FnMut() -> Result<EvalSummary>,
) -> Result<Outcome> {
    let built = match build() {
        Ok(a) => a,
        Err(e) => {
            return Ok(Outcome::Skipped {
                reason: format!("build failed: {e:#}"),
            })
        }
    };
    let checks = run_checks()?;
    if let Some(bad) = checks.iter().find(|r| !r.ok) {
        return Ok(Outcome::Skipped {
            reason: format!("check failed: {}", bad.command),
        });
    }
    let evalsum = run_eval()?;
    if let Some(bad) = evalsum.reports.iter().find(|r| r.status != Status::Passed) {
        return Ok(Outcome::Skipped {
            reason: format!("eval case failed: {}", bad.name),
        });
    }
    install(home, version, &built)?;
    swap_current(home, version)?;
    Ok(Outcome::Swapped {
        version: version.to_string(),
    })
}

fn install(home: &Path, version: &str, artifact: &Artifact) -> Result<()> {
    let dir = install_dir(home, version);
    std::fs::create_dir_all(&dir)?;
    let bin = dir.join("harn");
    std::fs::copy(&artifact.binary, &bin)
        .with_context(|| format!("copying {} to {}", artifact.binary.display(), bin.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&bin)?.permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&bin, perm)?;
    }
    if let Some(web) = &artifact.web_dist {
        let dest = dir.join("web/dist");
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        copy_dir(web, &dest)?;
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

/// Atomically repoints `current` to `version`'s install, first moving the
/// old `current` to `previous`.
fn swap_current(home: &Path, version: &str) -> Result<()> {
    let dir = versions_dir(home);
    std::fs::create_dir_all(&dir)?;
    if let Some(old) = current_version(home) {
        relink(&dir, "previous", &old)?;
    }
    relink(&dir, "current", version)?;
    Ok(())
}

/// Atomically repoints `dir/name` to `dir/target`.
fn relink(dir: &Path, name: &str, target: &str) -> Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    symlink(dir.join(target), &tmp)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

/// Swaps `current` back to `previous`. Errors clearly when there is no
/// `previous` to roll back to; leaves everything untouched in that case.
pub fn rollback(home: &Path) -> Result<Outcome> {
    let dir = versions_dir(home);
    let previous = previous_version(home).context("no previous version to roll back to")?;
    let current = current_version(home);
    relink(&dir, "current", &previous)?;
    if let Some(current) = current {
        relink(&dir, "previous", &current)?;
    }
    Ok(Outcome::Swapped { version: previous })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;

    fn passing_checks() -> Vec<CheckResult> {
        vec![CheckResult {
            command: "cargo test".into(),
            ok: true,
            exit_code: Some(0),
            duration_ms: 1,
            errors: String::new(),
        }]
    }

    fn case_report(name: &str, status: Status) -> crate::eval::CaseReport {
        crate::eval::CaseReport {
            name: name.to_string(),
            base: "abc123".into(),
            status,
            attempts: 1,
            usage: crate::agent::Usage::default(),
            cost_usd: 0.0,
            duration_ms: 1,
            log: PathBuf::from("log.jsonl"),
            review_rounds: None,
        }
    }

    fn passing_eval() -> EvalSummary {
        EvalSummary {
            reports: vec![case_report("a", Status::Passed)],
            results_log: PathBuf::from("results.jsonl"),
        }
    }

    fn artifact(home: &Path) -> Result<Artifact> {
        let bin = home.join("built-harn");
        std::fs::write(&bin, "#!/bin/sh\n")?;
        Ok(Artifact {
            binary: bin,
            web_dist: None,
        })
    }

    #[test]
    fn swaps_current_and_previous_when_every_gate_passes() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let outcome = build_and_swap(
            home,
            "v1",
            || artifact(home),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::Swapped {
                version: "v1".into()
            }
        );
        assert_eq!(current_version(home), Some("v1".into()));
        assert_eq!(previous_version(home), None);
        assert!(install_dir(home, "v1").join("harn").exists());

        let outcome = build_and_swap(
            home,
            "v2",
            || artifact(home),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::Swapped {
                version: "v2".into()
            }
        );
        assert_eq!(current_version(home), Some("v2".into()));
        assert_eq!(previous_version(home), Some("v1".into()));
    }

    #[test]
    fn a_build_failure_skips_and_names_the_build_gate() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let outcome = build_and_swap(
            home,
            "v1",
            || -> Result<Artifact> { bail!("compile error") },
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        match outcome {
            Outcome::Skipped { reason } => assert!(reason.contains("build failed")),
            other => panic!("{other:?}"),
        }
        assert_eq!(current_version(home), None);
    }

    #[test]
    fn a_failing_check_skips_and_names_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let failing = vec![CheckResult {
            command: "cargo clippy".into(),
            ok: false,
            exit_code: Some(1),
            duration_ms: 1,
            errors: "boom".into(),
        }];
        let outcome = build_and_swap(
            home,
            "v1",
            || artifact(home),
            move || Ok(failing.clone()),
            || Ok(passing_eval()),
        )
        .unwrap();
        match outcome {
            Outcome::Skipped { reason } => assert!(reason.contains("cargo clippy")),
            other => panic!("{other:?}"),
        }
        assert_eq!(current_version(home), None);
    }

    #[test]
    fn a_failing_eval_case_skips_and_names_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let eval = EvalSummary {
            reports: vec![case_report("max-attempts-flag", Status::Failed)],
            results_log: PathBuf::from("results.jsonl"),
        };
        let outcome = build_and_swap(
            home,
            "v1",
            || artifact(home),
            || Ok(passing_checks()),
            move || Ok(eval.clone()),
        )
        .unwrap();
        match outcome {
            Outcome::Skipped { reason } => assert!(reason.contains("max-attempts-flag")),
            other => panic!("{other:?}"),
        }
        assert_eq!(current_version(home), None);
    }

    #[test]
    fn rollback_without_a_previous_version_errors_clearly() {
        let home = tempfile::tempdir().unwrap();
        let err = rollback(home.path()).unwrap_err();
        assert!(err.to_string().contains("no previous version"));
    }

    #[test]
    fn rollback_swaps_current_and_previous() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        build_and_swap(
            home,
            "v1",
            || artifact(home),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        build_and_swap(
            home,
            "v2",
            || artifact(home),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        assert_eq!(current_version(home), Some("v2".into()));
        assert_eq!(previous_version(home), Some("v1".into()));

        let outcome = rollback(home).unwrap();
        assert_eq!(
            outcome,
            Outcome::Swapped {
                version: "v1".into()
            }
        );
        assert_eq!(current_version(home), Some("v1".into()));
        assert_eq!(previous_version(home), Some("v2".into()));
    }
}
