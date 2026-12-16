//! A runtime docker rejects fails the card once, with docker's message, and
//! is never retried without `--runtime`.

use std::os::unix::fs::PermissionsExt;

#[test]
fn a_rejected_runtime_fails_start_with_dockers_stderr_and_no_retry() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let log = d.path().join("docker.log");
    let docker = bin.join("docker");
    std::fs::write(
        &docker,
        format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{}'\n\
             if [ \"$1\" = run ]; then\n\
               echo 'docker: Error response from daemon: unknown or invalid runtime name: nope.' >&2\n\
               exit 125\n\
             fi\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The only test in this binary, so changing PATH races with nothing.
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );

    let cfg = harn::config::Config::parse("[env]\nimage = 'img:1'\nruntime = 'nope'").unwrap();
    let env = cfg.env.unwrap();
    let work = d.path().join("w");
    std::fs::create_dir(&work).unwrap();
    let err = harn::container::start(&env, "p", "harn/x", "harn-x", &work).unwrap_err();
    let m = format!("{err:#}");
    assert!(m.contains("unknown or invalid runtime name: nope"), "{m}");

    let calls = std::fs::read_to_string(&log).unwrap();
    let runs: Vec<&str> = calls.lines().filter(|l| l.starts_with("run ")).collect();
    assert_eq!(runs.len(), 1, "{calls}");
    assert!(runs[0].contains("--runtime nope"), "{calls}");
}
