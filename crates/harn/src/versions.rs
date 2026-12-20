//! A versioned install of harn under `<home>/bin/<version>/`, with
//! `current`/`previous` symlinks picking which one `harn serve` runs.
//!
//! [`build_and_swap`] only repoints `current` once a freshly built version
//! has passed the project's checks and its reference eval, so a merge with a
//! broken build or a failing check can never take the running service down
//! with it. [`rollback`] swaps `current` back to `previous` by hand.

#[cfg(unix)]
use std::os::unix::fs::symlink;

/// `current`/`previous` point at version folders: a directory symlink on
/// Windows (which needs Developer Mode or admin rights to create).
#[cfg(windows)]
fn symlink(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(src, dst)
}
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::bench::{self, BenchStatus, BenchSummary};
use crate::checks::{self, CheckResult};
use crate::config::{Config, GateMode};
use crate::eval::{self, EvalSummary};
use crate::git;
use crate::run::Status;
use crate::update;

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
    Swapped {
        version: String,
    },
    /// `version` is already `current`: nothing was built or installed.
    UpToDate {
        version: String,
    },
    Skipped {
        reason: String,
    },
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

/// The binary `current` points at: what the OS service runs, whether or
/// not anything is installed there yet.
pub fn current_binary(home: &Path) -> PathBuf {
    versions_dir(home).join("current").join("harn")
}

fn source_file(home: &Path) -> PathBuf {
    versions_dir(home).join("source")
}

/// Remembers the checkout versions are built from, since the installed
/// binary no longer sits inside it.
pub fn record_source(home: &Path, repo: &Path) -> Result<()> {
    std::fs::create_dir_all(versions_dir(home))?;
    std::fs::write(source_file(home), repo.to_string_lossy().as_bytes())?;
    Ok(())
}

/// The checkout recorded by [`record_source`], if it is still one.
pub fn recorded_source(home: &Path) -> Option<update::Source> {
    let text = std::fs::read_to_string(source_file(home)).ok()?;
    update::Source::at(Path::new(text.trim()), true)
}

/// Installs `artifact` as `version` and makes it `current`, without gates:
/// for the first install, when there is nothing to protect yet.
pub fn install_current(home: &Path, version: &str, artifact: &Artifact) -> Result<()> {
    install(home, version, artifact)?;
    swap_current(home, version)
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
    build: impl FnMut() -> Result<Artifact>,
    run_checks: impl FnMut() -> Result<Vec<CheckResult>>,
    run_eval: impl FnMut() -> Result<EvalSummary>,
) -> Result<Outcome> {
    build_and_swap_with_bench(home, version, build, run_checks, run_eval, || Ok(None))
}

/// One bench run for the gate, and where its baseline lives.
pub struct BenchRun {
    pub summary: BenchSummary,
    /// `Some` records the run as the baseline on a swap; judging against it
    /// needs `no_regression`.
    pub baseline: Option<Baseline>,
    pub no_regression: bool,
}

/// The baseline pointer file and this run's result file (already in the
/// same `.harn/evals` folder).
pub struct Baseline {
    pub pointer: PathBuf,
    pub results: PathBuf,
}

/// The result file the baseline pointer names, when both exist.
fn baseline_file(pointer: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(pointer).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let file = pointer.parent()?.join(v["results"].as_str()?);
    file.is_file().then_some(file)
}

/// Compares `new_results` with the baseline `pointer` names. `None` when
/// there is no baseline or nothing got worse; else the refusal reason naming
/// each worse case and metric. Pass/fail, cost and turns block; duration and
/// tokens do not. A skipped run is left out, and a case failing in both runs
/// is no regression.
pub fn no_regression_verdict(pointer: &Path, new_results: &Path) -> Result<Option<String>> {
    use crate::compare::{compare_events, Presence, Verdict};
    let Some(base) = baseline_file(pointer) else {
        return Ok(None);
    };
    let load = |p: &Path| -> Result<Vec<serde_json::Value>> {
        let mut events = crate::runs::read_jsonl(p).with_context(|| p.display().to_string())?;
        events.retain(|e| e["status"] != "skipped");
        Ok(events)
    };
    let cmp = compare_events("baseline", "new", &load(&base)?, &load(new_results)?);
    let mut worse = Vec::new();
    for case in cmp.cases.iter().filter(|c| c.presence == Presence::Both) {
        for metric in ["pass_rate", "cost_usd", "turns"] {
            let Some(m) = case.metrics.get(metric) else {
                continue;
            };
            let lost_all = metric == "pass_rate" && m.a >= 1.0 && m.b <= 0.0;
            if m.verdict == Verdict::Worse || lost_all {
                worse.push(format!("{} {metric}", case.name));
            }
        }
    }
    Ok((!worse.is_empty()).then(|| format!("regression: {}", worse.join(", "))))
}

fn write_baseline(b: &Baseline) -> Result<()> {
    let name = b
        .results
        .file_name()
        .context("result file has no name")?
        .to_string_lossy()
        .into_owned();
    let tmp = b.pointer.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::json!({ "results": name }).to_string())?;
    std::fs::rename(&tmp, &b.pointer)?;
    Ok(())
}

/// [`build_and_swap`] plus a bench gate: `run_bench` returns `None` when the
/// gate is off, or the suite's summary, whose failed or timed out cases keep
/// the version from being installed (skipped cases do not).
pub fn build_and_swap_with_bench(
    home: &Path,
    version: &str,
    build: impl FnMut() -> Result<Artifact>,
    run_checks: impl FnMut() -> Result<Vec<CheckResult>>,
    run_eval: impl FnMut() -> Result<EvalSummary>,
    mut run_bench: impl FnMut() -> Result<Option<BenchSummary>>,
) -> Result<Outcome> {
    build_and_swap_gated(home, version, build, run_checks, run_eval, || {
        Ok(run_bench()?.map(|summary| BenchRun {
            summary,
            baseline: None,
            no_regression: false,
        }))
    })
}

/// [`build_and_swap_with_bench`] where the bench can be judged against a
/// baseline instead of all-pass, and a swap moves the baseline.
pub fn build_and_swap_gated(
    home: &Path,
    version: &str,
    mut build: impl FnMut() -> Result<Artifact>,
    mut run_checks: impl FnMut() -> Result<Vec<CheckResult>>,
    mut run_eval: impl FnMut() -> Result<EvalSummary>,
    mut run_bench: impl FnMut() -> Result<Option<BenchRun>>,
) -> Result<Outcome> {
    if current_version(home).as_deref() == Some(version) {
        return Ok(Outcome::UpToDate {
            version: version.to_string(),
        });
    }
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
    let bench = run_bench()?;
    if let Some(run) = &bench {
        if run.no_regression {
            if let Some(b) = &run.baseline {
                if baseline_file(&b.pointer).is_none() {
                    eprintln!(
                        "harn: no baseline for {}; this run is the baseline",
                        b.pointer
                            .file_stem()
                            .and_then(|n| n.to_str())
                            .and_then(|n| n.strip_prefix("baseline-"))
                            .unwrap_or("the suite")
                    );
                } else if let Some(reason) = no_regression_verdict(&b.pointer, &b.results)? {
                    return Ok(Outcome::Skipped { reason });
                }
            }
        } else {
            let failed = run
                .summary
                .reports
                .iter()
                .find(|r| matches!(r.status, BenchStatus::Failed | BenchStatus::Timeout));
            if let Some(bad) = failed {
                return Ok(Outcome::Skipped {
                    reason: format!("bench case failed: {}", bad.name),
                });
            }
        }
    }
    install(home, version, &built)?;
    swap_current(home, version)?;
    if let Some(b) = bench.as_ref().and_then(|r| r.baseline.as_ref()) {
        write_baseline(b)?;
    }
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

/// Builds the binary checked out at `repo` (reusing
/// [`update::build_cargo`]), plus the web app's `dist` when `build_web` is
/// set (reusing [`update::build_web_app`], always installing its packages
/// since a freshly built worktree has no `node_modules` of its own).
pub fn build_artifact(repo: &Path, release: bool, build_web: bool) -> Result<Artifact> {
    let mut step = |_: &str, _: &str| {};
    let binary = update::build_cargo(repo, release, &mut step)?;
    let web_dist = build_web
        .then(|| update::build_web_app(repo, true, &mut step))
        .transpose()?;
    Ok(Artifact { binary, web_dist })
}

/// Builds `rev` in a fresh worktree off `repo`, runs the project's checks
/// (`cfg.checks`) and its reference eval suite (`eval_cases`) there, plus the
/// `[bench]` suite (`bench_cases`) when `cfg.bench.gate` is on, and on full
/// success installs the result as the new `current` version (see
/// [`build_and_swap`]). The worktree is always removed afterward, whatever
/// the outcome.
#[allow(clippy::too_many_arguments)]
pub fn gate_and_swap_revision(
    repo: &Path,
    home: &Path,
    rev: &str,
    release: bool,
    build_web: bool,
    cfg: &Config,
    eval_cases: &[eval::Case],
    bench_cases: &[bench::Case],
) -> Result<Outcome> {
    let root = git::repo_root(repo)?;
    let version = git::resolve_rev(&root, rev)?;
    if current_version(home).as_deref() == Some(version.as_str()) {
        return Ok(Outcome::UpToDate { version });
    }
    let slug = format!("upgrade-{}", &version[..12.min(version.len())]);
    let wt = git::create_worktree(&root, &slug, &version)?;
    let outcome = build_and_swap_gated(
        home,
        &version,
        || build_artifact(&wt.path, release, build_web),
        || checks::run_all(&wt.path, &cfg.checks, None),
        || {
            let cases: Vec<&eval::Case> = eval_cases.iter().collect();
            eval::run_suite(&wt.path, &cases, cfg, false)
        },
        || {
            let Some(suite) = cfg.bench.suite.as_deref().filter(|_| cfg.bench.gate) else {
                return Ok(None);
            };
            let name = bench::suite_name(&bench::resolve_suite(&wt.path, suite));
            let cases: Vec<&bench::Case> = bench_cases.iter().collect();
            let no_regression = cfg.bench.gate_mode == GateMode::NoRegression;
            let repeat = if no_regression { cfg.bench.repeat } else { 1 };
            let summary = bench::run_suite_repeated(&wt.path, &name, &cases, cfg, 0.0, repeat)?;
            // The worktree is deleted afterward: keep the result file.
            let evals = crate::runs::evals_dir(&root);
            std::fs::create_dir_all(&evals)?;
            let file = summary
                .results_log
                .file_name()
                .context("result file has no name")?
                .to_string_lossy()
                .into_owned();
            let kept = evals.join(format!("gate-{file}"));
            std::fs::copy(&summary.results_log, &kept)?;
            Ok(Some(BenchRun {
                summary,
                baseline: Some(Baseline {
                    pointer: evals.join(format!("baseline-{name}.json")),
                    results: kept,
                }),
                no_regression,
            }))
        },
    );
    git::remove_worktree(&root, &wt)?;
    outcome
}

// The fake builds and agents are `#!/bin/sh` scripts.
#[cfg(all(test, unix))]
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
            route: None,
            repeat: 0,
            turns: 0,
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

    fn bench_report(name: &str, status: BenchStatus) -> crate::bench::BenchReport {
        crate::bench::BenchReport {
            suite: "bench".into(),
            name: name.to_string(),
            base: "f".into(),
            status,
            attempts: 1,
            usage: crate::agent::Usage::default(),
            cost_usd: 0.0,
            duration_ms: 1,
            log: PathBuf::new(),
            review_rounds: None,
            repeat: 0,
            turns: 1,
            cards: crate::bench::CardCount {
                landed: 1,
                total: 1,
            },
            harn_version: "t".into(),
        }
    }

    fn bench_of(reports: Vec<crate::bench::BenchReport>) -> BenchSummary {
        BenchSummary {
            reports,
            results_log: PathBuf::from("results.jsonl"),
        }
    }

    fn gate_with_bench(home: &Path, bench: Option<BenchSummary>, ran: &mut bool) -> Outcome {
        build_and_swap_with_bench(
            home,
            "v1",
            || artifact(home),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
            || {
                *ran = true;
                Ok(bench.clone())
            },
        )
        .unwrap()
    }

    #[test]
    fn gate_off_ignores_the_bench_suite() {
        let home = tempfile::tempdir().unwrap();
        let outcome = build_and_swap(
            home.path(),
            "v1",
            || artifact(home.path()),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Swapped { .. }));
        let mut ran = false;
        let home2 = tempfile::tempdir().unwrap();
        let outcome = gate_with_bench(home2.path(), None, &mut ran);
        assert!(ran && matches!(outcome, Outcome::Swapped { .. }));
    }

    #[test]
    fn gate_on_blocks_a_failing_bench_case_and_swaps_on_pass() {
        let home = tempfile::tempdir().unwrap();
        let mut ran = false;
        let failing = bench_of(vec![
            bench_report("ok", BenchStatus::Passed),
            bench_report("broken", BenchStatus::Failed),
        ]);
        let outcome = gate_with_bench(home.path(), Some(failing), &mut ran);
        assert_eq!(
            outcome,
            Outcome::Skipped {
                reason: "bench case failed: broken".into()
            }
        );
        assert_eq!(current_version(home.path()), None);

        let passing = bench_of(vec![
            bench_report("ok", BenchStatus::Passed),
            bench_report("no-docker", BenchStatus::Skipped),
        ]);
        let outcome = gate_with_bench(home.path(), Some(passing), &mut ran);
        assert!(matches!(outcome, Outcome::Swapped { .. }));
        assert_eq!(current_version(home.path()), Some("v1".into()));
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
    fn the_installed_version_is_not_reinstalled() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let ok = |v: &str| {
            build_and_swap(
                home,
                v,
                || artifact(home),
                || Ok(passing_checks()),
                || Ok(passing_eval()),
            )
            .unwrap()
        };
        ok("v1");
        ok("v2");
        let again = build_and_swap(
            home,
            "v2",
            || -> Result<Artifact> { panic!("must not build") },
            || Ok(passing_checks()),
            || Ok(passing_eval()),
        )
        .unwrap();
        assert_eq!(
            again,
            Outcome::UpToDate {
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

    /// End-to-end: a real (trivial) `cargo build` of the revision checked
    /// out in a fresh worktree, real [`checks::run_all`] and real
    /// [`eval::run_suite`] (against a fake agent, so no network is needed),
    /// wired through [`gate_and_swap_revision`].
    #[test]
    fn gate_and_swap_revision_builds_checks_evals_and_installs() {
        use std::os::unix::fs::PermissionsExt;

        let repo = crate::git::tests::temp_repo();
        let root = git::repo_root(repo.path()).unwrap();

        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"harn\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

        let agent = root.join("fake-agent");
        let result = r#"{"type":"result","is_error":false,"result":"ok","session_id":"s1","num_turns":1,"total_cost_usd":0.0,"usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}"#;
        std::fs::write(&agent, format!("#!/bin/sh\necho ok\necho '{result}'\n")).unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

        git::commit_all(&root, "add a trivial cargo project and a fake agent").unwrap();
        let rev = git::head(&root).unwrap();

        let cfg = Config {
            checks: vec!["true".into()],
            max_attempts: 1,
            agent: crate::config::AgentConfig {
                command: agent.to_string_lossy().into_owned(),
                ..Default::default()
            },
            ..Default::default()
        };
        let case = eval::Case {
            name: "noop".into(),
            base: rev.clone(),
            task: "do nothing".into(),
            checks: Some(vec!["true".into()]),
            memory: Vec::new(),
            retrieval: None,
            fixture: None,
        };

        let home = tempfile::tempdir().unwrap();
        let outcome =
            gate_and_swap_revision(&root, home.path(), "HEAD", false, false, &cfg, &[case], &[])
                .unwrap();

        assert_eq!(
            outcome,
            Outcome::Swapped {
                version: rev.clone()
            }
        );
        assert_eq!(current_version(home.path()), Some(rev.clone()));
        assert!(install_dir(home.path(), &rev).join("harn").exists());

        // The gate's own worktree is cleaned up either way.
        assert_eq!(
            git::git(&root, &["branch", "--list", "harn/upgrade-*"]).unwrap(),
            ""
        );
    }

    fn write_results(dir: &Path, file: &str, case: &str, runs: &[(&str, f64, u64)]) {
        let lines: Vec<String> = runs
            .iter()
            .map(|(status, cost, turns)| {
                serde_json::json!({"event": "case", "name": case, "status": status,
                    "cost_usd": cost, "turns": turns, "duration_ms": 1000,
                    "usage": {"input_tokens": 10, "output_tokens": 5}})
                .to_string()
            })
            .collect();
        std::fs::write(dir.join(file), lines.join("\n") + "\n").unwrap();
    }

    fn pointer_target(dir: &Path) -> Option<String> {
        let text = std::fs::read_to_string(dir.join("baseline-bench.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["results"].as_str().map(str::to_string)
    }

    /// Runs the gate with `new` results against an optional `old` baseline.
    fn gate_regression(
        old: Option<&[(&str, f64, u64)]>,
        new: &[(&str, f64, u64)],
    ) -> (Outcome, tempfile::TempDir, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        let evals = tempfile::tempdir().unwrap();
        if let Some(old) = old {
            write_results(evals.path(), "old.jsonl", "c", old);
            std::fs::write(
                evals.path().join("baseline-bench.json"),
                r#"{"results":"old.jsonl"}"#,
            )
            .unwrap();
        }
        write_results(evals.path(), "new.jsonl", "c", new);
        let outcome = build_and_swap_gated(
            home.path(),
            "v1",
            || artifact(home.path()),
            || Ok(passing_checks()),
            || Ok(passing_eval()),
            || {
                Ok(Some(BenchRun {
                    summary: bench_of(vec![bench_report("c", BenchStatus::Passed)]),
                    baseline: Some(Baseline {
                        pointer: evals.path().join("baseline-bench.json"),
                        results: evals.path().join("new.jsonl"),
                    }),
                    no_regression: true,
                }))
            },
        )
        .unwrap();
        (outcome, home, evals)
    }

    #[test]
    fn gate_no_regression_blocks_a_worse_cost_and_names_it() {
        let p = "passed";
        let (o, _h, e) = gate_regression(
            Some(&[(p, 1.0, 5), (p, 1.1, 5), (p, 0.9, 5)]),
            &[(p, 3.0, 5), (p, 3.1, 5), (p, 2.9, 5)],
        );
        let Outcome::Skipped { reason } = o else {
            panic!("{o:?}")
        };
        assert!(reason.starts_with("regression:") && reason.contains("c cost_usd"));
        assert!(!reason.contains("turns"));
        assert_eq!(pointer_target(e.path()).as_deref(), Some("old.jsonl"));
    }

    #[test]
    fn gate_no_regression_blocks_more_turns() {
        let p = "passed";
        let (o, _h, e) = gate_regression(
            Some(&[(p, 1.0, 5), (p, 1.0, 6), (p, 1.0, 5)]),
            &[(p, 1.0, 20), (p, 1.0, 21), (p, 1.0, 20)],
        );
        let Outcome::Skipped { reason } = o else {
            panic!("{o:?}")
        };
        assert!(reason.contains("c turns") && !reason.contains("cost_usd"));
        assert_eq!(pointer_target(e.path()).as_deref(), Some("old.jsonl"));
    }

    #[test]
    fn gate_no_regression_passes_noise() {
        let p = "passed";
        let (o, h, e) = gate_regression(
            Some(&[(p, 1.0, 5), (p, 1.4, 6), (p, 0.8, 4)]),
            &[(p, 1.1, 5), (p, 0.9, 6), (p, 1.3, 4)],
        );
        assert!(matches!(o, Outcome::Swapped { .. }), "{o:?}");
        assert_eq!(current_version(h.path()), Some("v1".into()));
        assert_eq!(pointer_target(e.path()).as_deref(), Some("new.jsonl"));
    }

    #[test]
    fn gate_no_regression_passes_without_baseline_and_records_one() {
        let (o, _h, e) = gate_regression(None, &[("passed", 1.0, 5)]);
        assert!(matches!(o, Outcome::Swapped { .. }), "{o:?}");
        assert_eq!(pointer_target(e.path()).as_deref(), Some("new.jsonl"));
    }

    #[test]
    fn gate_no_regression_blocks_pass_to_fail() {
        let (o, _h, e) = gate_regression(Some(&[("passed", 1.0, 5)]), &[("failed", 1.0, 5)]);
        let Outcome::Skipped { reason } = o else {
            panic!("{o:?}")
        };
        assert!(reason.contains("c pass_rate"), "{reason}");
        assert_eq!(pointer_target(e.path()).as_deref(), Some("old.jsonl"));
    }

    #[test]
    fn a_case_failing_in_both_or_skipped_is_not_a_regression() {
        let (o, _h, _e) = gate_regression(Some(&[("failed", 1.0, 5)]), &[("failed", 1.0, 5)]);
        assert!(matches!(o, Outcome::Swapped { .. }), "{o:?}");
        let (o, _h, _e) = gate_regression(Some(&[("passed", 1.0, 5)]), &[("skipped", 0.0, 0)]);
        assert!(matches!(o, Outcome::Swapped { .. }), "{o:?}");
    }
}
