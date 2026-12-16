//! A card's container: with `[env]` set, the agent CLI and the checks run
//! through `docker exec` in one container per card, with the card's worktree
//! mounted at the same path. Without `[env]` nothing here is called.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use crate::config::{AgentHomeMode, DevContainer, EnvConfig};

/// HOME in the container for `[env] user = "root"`: the image's own.
pub const ROOT_HOME: &str = "/root";

/// HOME in the container for any other user: a tmpfs owned by that uid, so
/// the agent can write its session state next to the mounted login (`/root`
/// is usually mode 0700 and closed to other uids).
pub const USER_HOME: &str = "/home/harn";

/// HOME for the container's user: `/root` for root (no `--user`), else
/// [`USER_HOME`].
pub fn container_home(user: Option<&str>) -> &'static str {
    match user {
        None => ROOT_HOME,
        Some(_) => USER_HOME,
    }
}

/// A line for the card's notes about the agent's login in its container.
/// Only formats the path: nothing under it is read.
pub fn agent_home_note(env: &EnvConfig) -> Option<String> {
    Some(match env.agent_home.as_deref() {
        None => "no agent login in the container: set [env] agent_home to your CLI config \
             directory (for Claude Code, ~/.claude) to mount it"
            .to_string(),
        Some(p) => {
            let mode = match env.agent_home_mode {
                AgentHomeMode::Ro => "ro",
                AgentHomeMode::Rw => "rw",
            };
            let home = if env.user == "root" {
                ROOT_HOME
            } else {
                USER_HOME
            };
            format!("mounts {p} at {home}/.claude ({mode}) for the agent's login")
        }
    })
}

/// A running container for one card.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Container {
    pub name: String,
    /// Where commands run inside the container (the worktree path).
    pub workdir: PathBuf,
    /// The card's compose project (its services), when `[env] services` is set.
    pub compose: Option<Compose>,
    /// `uid:gid` the container's processes run as; `None` runs as the
    /// image's user (root, for `[env] user = "root"`).
    pub user: Option<String>,
}

/// A card's compose project: its own network and ports.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Compose {
    pub project: String,
    pub file: PathBuf,
}

/// Label on every card container, valued with the container's name, so the
/// server can find leftovers after a restart.
pub const CARD_LABEL: &str = "harn.card";
/// Label holding the project key, to list a project's containers.
pub const PROJECT_LABEL: &str = "harn.project";
/// Label holding the card's compose project, if it has one.
pub const COMPOSE_LABEL: &str = "harn.compose";

fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The project key used in docker names: the repository folder's name.
pub fn project_key(repo: &Path) -> String {
    safe(
        &repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    )
}

/// The compose project of a card: `harn-<project>-<slug>`.
pub fn compose_project(project: &str, branch: &str) -> String {
    let slug = branch.strip_prefix("harn/").unwrap_or(branch);
    format!("harn-{}-{}", safe(project), safe(slug))
}

/// The cache volume for one cache dir of a project (shared by its cards).
pub fn cache_volume(project: &str, dir: &str) -> String {
    format!(
        "harn-cache-{}-{}",
        safe(project),
        safe(dir.trim_matches('/'))
    )
}

/// `docker compose -p <project> [-f <file>] <rest...>`, without `docker`.
pub fn compose_args(project: &str, file: Option<&Path>, rest: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = vec!["compose".into(), "-p".into(), project.into()];
    if let Some(f) = file {
        a.extend(["-f".into(), f.display().to_string()]);
    }
    a.extend(rest.iter().map(|s| s.to_string()));
    a
}

fn quiet(args: &[String]) {
    let _ = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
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
/// With `[env] services`, the card's compose project comes up first and the
/// container joins its network; `[env] cache` dirs get the project's shared
/// cache volumes.
pub fn start(
    env: &EnvConfig,
    project: &str,
    branch: &str,
    name: &str,
    workdir: &Path,
) -> Result<Container> {
    if let Some(h) = env.agent_home.as_deref() {
        if !Path::new(h).is_dir() {
            bail!("[env] agent_home {h} is not a directory");
        }
    }
    let user = resolve_user(&env.user)?;
    let image = match resolve_image(env, workdir, project)? {
        Image::Name(n) => n,
        Image::Build {
            tag,
            dockerfile,
            context,
        } => {
            let out = Command::new("docker")
                .args(build_args(&tag, &dockerfile, &context))
                .stdin(Stdio::null())
                .output()
                .context("failed to start `docker`; is it installed and on PATH?")?;
            if !out.status.success() {
                bail!(
                    "could not build `{}`: {}",
                    dockerfile.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            tag
        }
    };
    quiet(&["rm".into(), "-f".into(), name.into()]);
    let compose = match &env.services {
        Some(f) => {
            let c = Compose {
                project: compose_project(project, branch),
                file: workdir.join(f),
            };
            let up = compose_args(&c.project, Some(&c.file), &["up", "-d", "--wait"]);
            let out = Command::new("docker")
                .args(&up)
                .stdin(Stdio::null())
                .output()
                .context("failed to start `docker`; is it installed and on PATH?")?;
            if !out.status.success() {
                quiet(&compose_args(&c.project, Some(&c.file), &["down", "-v"]));
                bail!(
                    "could not start services from `{f}`: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Some(c)
        }
        None => None,
    };
    let run = run_args(
        env,
        &image,
        project,
        name,
        workdir,
        compose.as_ref(),
        user.as_deref(),
    );
    for dir in &env.cache {
        quiet(&["volume".into(), "create".into(), cache_volume(project, dir)]);
    }
    let out = Command::new("docker")
        .args(&run)
        .stdin(Stdio::null())
        .output()
        .context("failed to start `docker`; is it installed and on PATH?")?;
    if !out.status.success() {
        if let Some(c) = &compose {
            quiet(&compose_args(&c.project, Some(&c.file), &["down", "-v"]));
        }
        return Err(run_error(&image, &out.stderr));
    }
    Ok(Container {
        name: name.to_string(),
        workdir: workdir.to_path_buf(),
        compose,
        user,
    })
}

/// The error for a failed `docker run`, carrying docker's stderr (which names
/// an unknown `--runtime`). The run is never retried without the flag.
fn run_error(image: &str, stderr: &[u8]) -> anyhow::Error {
    anyhow::anyhow!(
        "could not start container from `{image}`: {}",
        String::from_utf8_lossy(stderr).trim()
    )
}

/// The `uid:gid` for `--user` from `[env] user`: `host` is this process's
/// user (from `id -u` and `id -g`), `root` is none, else the value as given.
fn resolve_user(spec: &str) -> Result<Option<String>> {
    match spec {
        "root" => Ok(None),
        "host" => {
            let id = |flag: &str| -> Result<String> {
                let out = Command::new("id")
                    .arg(flag)
                    .stdin(Stdio::null())
                    .output()
                    .context("failed to run `id`")?;
                if !out.status.success() {
                    bail!("`id {flag}` failed");
                }
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            };
            Ok(Some(format!("{}:{}", id("-u")?, id("-g")?)))
        }
        other => Ok(Some(other.to_string())),
    }
}

/// Where the container's image comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Image {
    Name(String),
    /// Built from a devcontainer's Dockerfile.
    Build {
        tag: String,
        dockerfile: PathBuf,
        context: PathBuf,
    },
}

/// Drops `//` and `/* */` comments from JSON with comments, keeping strings.
fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    let mut in_str = false;
    while let Some(c) = it.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                out.extend(it.next());
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && it.peek() == Some(&'/') {
            while it.peek().is_some_and(|&n| n != '\n') {
                it.next();
            }
        } else if c == '/' && it.peek() == Some(&'*') {
            it.next();
            while let Some(n) = it.next() {
                if n == '*' && it.peek() == Some(&'/') {
                    it.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The image for `env`: its `image`, else the devcontainer's `image` or
/// `build.dockerfile`, looked up under `root` (the card's worktree).
pub fn resolve_image(env: &EnvConfig, root: &Path, project: &str) -> Result<Image> {
    if let Some(i) = env.image.as_deref().filter(|i| !i.trim().is_empty()) {
        return Ok(Image::Name(i.to_string()));
    }
    let rel = match &env.devcontainer {
        Some(DevContainer::Path(p)) if !p.trim().is_empty() => p.as_str(),
        _ => ".devcontainer/devcontainer.json",
    };
    let file = root.join(rel);
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("[env] has no image and {} cannot be read", file.display()))?;
    let v: serde_json::Value = serde_json::from_str(&strip_jsonc(&text))
        .with_context(|| format!("{} is not valid JSON", file.display()))?;
    if let Some(i) = v["image"].as_str() {
        return Ok(Image::Name(i.to_string()));
    }
    let dir = file.parent().unwrap_or(root);
    match v["build"]["dockerfile"].as_str() {
        Some(d) => Ok(Image::Build {
            tag: format!("harn-devcontainer-{}", safe(project)),
            dockerfile: dir.join(d),
            context: dir.join(v["build"]["context"].as_str().unwrap_or(".")),
        }),
        None => bail!(
            "{} has neither `image` nor `build.dockerfile`",
            file.display()
        ),
    }
}

/// `docker build -t <tag> -f <dockerfile> <context>`, without `docker`.
pub fn build_args(tag: &str, dockerfile: &Path, context: &Path) -> Vec<String> {
    vec![
        "build".into(),
        "-t".into(),
        tag.into(),
        "-f".into(),
        dockerfile.display().to_string(),
        context.display().to_string(),
    ]
}

/// The `docker run` arguments for a card's container: labelled, with the
/// worktree mounted at the same path and the project's cache volumes.
pub fn run_args(
    env: &EnvConfig,
    image: &str,
    project: &str,
    name: &str,
    workdir: &Path,
    compose: Option<&Compose>,
    user: Option<&str>,
) -> Vec<String> {
    let wd = workdir.display().to_string();
    let mut run: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        name.into(),
        "--label".into(),
        format!("{CARD_LABEL}={name}"),
        "--label".into(),
        format!("{PROJECT_LABEL}={}", safe(project)),
    ];
    if let Some(c) = compose {
        run.extend([
            "--label".into(),
            format!("{COMPOSE_LABEL}={}", c.project),
            "--network".into(),
            format!("{}_default", c.project),
        ]);
    }
    run.extend([
        "--cap-drop".into(),
        "ALL".into(),
        "--security-opt".into(),
        "no-new-privileges".into(),
        "--pids-limit".into(),
        env.pids_limit.to_string(),
    ]);
    if let Some(u) = user {
        run.extend(["--user".into(), u.into()]);
    }
    if let Some(c) = env.cpus {
        run.extend(["--cpus".into(), c.to_string()]);
    }
    if let Some(m) = &env.memory {
        run.extend(["--memory".into(), m.clone()]);
    }
    if let Some(r) = &env.runtime {
        run.extend(["--runtime".into(), r.clone()]);
    }
    run.extend(["-v".into(), format!("{wd}:{wd}")]);
    if let Some(h) = env.agent_home.as_deref() {
        let ro = if env.agent_home_mode == AgentHomeMode::Ro {
            ":ro"
        } else {
            ""
        };
        let home = container_home(user);
        if let Some((uid, gid)) = user.and_then(|u| u.split_once(':')) {
            run.extend([
                "--tmpfs".into(),
                format!("{home}:rw,exec,uid={uid},gid={gid},mode=0700"),
            ]);
        }
        run.extend([
            "-v".into(),
            format!("{h}:{home}/.claude{ro}"),
            "-e".into(),
            format!("HOME={home}"),
        ]);
    }
    for dir in &env.cache {
        run.extend(["-v".into(), format!("{}:{dir}", cache_volume(project, dir))]);
    }
    run.extend([
        "-w".into(),
        wd,
        image.into(),
        "sleep".into(),
        "infinity".into(),
    ]);
    run
}

/// Names of the containers labelled for `project`, running or not. Empty
/// when docker is unavailable.
pub fn list_for_project(project: &str) -> Vec<String> {
    let Ok(out) = Command::new("docker")
        .args(["ps", "-a", "--filter"])
        .arg(format!("label={PROJECT_LABEL}={}", safe(project)))
        .args(["--format", "{{.Names}}"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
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
    if let Some(u) = &c.user {
        a.extend(["--user".into(), u.clone()]);
    }
    a.push(c.name.clone());
    a.push(program.into());
    a.extend(args.iter().cloned());
    a
}

/// Removes the container, running or not, and its compose project with its
/// volumes. Errors are ignored: they may be gone. The shared cache volumes
/// stay.
pub fn stop(c: &Container) {
    quiet(&["rm".into(), "-f".into(), c.name.clone()]);
    if let Some(cp) = &c.compose {
        quiet(&compose_args(&cp.project, Some(&cp.file), &["down", "-v"]));
    }
}

/// Removes a card's container and compose project by name, as when the card
/// lands or is discarded (no [`Container`] at hand).
pub fn remove_card(project: &str, branch: &str) {
    quiet(&["rm".into(), "-f".into(), name_for(branch)]);
    quiet(&compose_args(
        &compose_project(project, branch),
        None,
        &["down", "-v"],
    ));
}

/// `(container name, compose project)` of every container labelled as a
/// card's. Empty when docker is unavailable.
pub fn labelled() -> Vec<(String, String)> {
    let fmt = format!("{{{{.Label \"{CARD_LABEL}\"}}}}\t{{{{.Label \"{COMPOSE_LABEL}\"}}}}");
    let Ok(out) = Command::new("docker")
        .args(["ps", "-a", "--filter"])
        .arg(format!("label={CARD_LABEL}"))
        .args(["--format", &fmt])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_labelled(&String::from_utf8_lossy(&out.stdout))
}

fn parse_labelled(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (name, compose) = l.split_once('\t').unwrap_or((l, ""));
            let name = name.trim();
            (!name.is_empty()).then(|| (name.to_string(), compose.trim().to_string()))
        })
        .collect()
}

/// Removes a labelled container found by [`labelled`] and its compose project.
pub fn remove_labelled(name: &str, compose: &str) {
    quiet(&["rm".into(), "-f".into(), name.into()]);
    if !compose.is_empty() {
        quiet(&compose_args(compose, None, &["down", "-v"]));
    }
}

/// Parses `docker ps -a -s --format '{{.Names}}\t{{.Size}}'` into the bytes
/// each container writes (the part before `(virtual ...)`).
pub fn parse_ps_sizes(text: &str) -> Vec<(String, u64)> {
    text.lines()
        .filter_map(|l| {
            let (name, size) = l.split_once('\t')?;
            let first = size.split('(').next()?.trim();
            Some((name.trim().to_string(), parse_size(first)?))
        })
        .collect()
}

/// `"1.5MB"` -> bytes (docker uses decimal units).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let at = s.find(|c: char| c.is_ascii_alphabetic())?;
    let n: f64 = s[..at].trim().parse().ok()?;
    let mult: f64 = match s[at..].to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => return None,
    };
    Some((n * mult) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_args_put_workdir_env_name_then_the_command() {
        let c = Container {
            name: "harn-x".into(),
            workdir: "/w/x".into(),
            ..Default::default()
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

    #[test]
    fn compose_args_name_the_project_and_file() {
        assert_eq!(
            compose_args(
                "harn-app-fix",
                Some(Path::new("/w/c.yml")),
                &["up", "-d", "--wait"]
            ),
            [
                "compose",
                "-p",
                "harn-app-fix",
                "-f",
                "/w/c.yml",
                "up",
                "-d",
                "--wait"
            ]
        );
        assert_eq!(
            compose_args("p", None, &["down", "-v"]),
            ["compose", "-p", "p", "down", "-v"]
        );
        assert_eq!(
            compose_project("My App", "harn/Fix It"),
            "harn-my-app-fix-it"
        );
        assert_eq!(
            cache_volume("app", "/root/.cache"),
            "harn-cache-app-root--cache"
        );
    }

    #[test]
    fn sizes_parse_from_docker_ps() {
        assert_eq!(parse_size("1.5MB"), Some(1_500_000));
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("junk"), None);
        let t = "harn-a\t2kB (virtual 120MB)\nharn-b\t0B (virtual 1GB)\nbad line\n";
        assert_eq!(
            parse_ps_sizes(t),
            [("harn-a".to_string(), 2000), ("harn-b".to_string(), 0)]
        );
        assert_eq!(
            parse_labelled("harn-a\tharn-p-a\nharn-b\t\n"),
            [
                ("harn-a".to_string(), "harn-p-a".to_string()),
                ("harn-b".to_string(), String::new())
            ]
        );
    }

    fn env(image: Option<&str>, dev: Option<DevContainer>) -> EnvConfig {
        EnvConfig {
            image: image.map(String::from),
            devcontainer: dev,
            services: None,
            cache: vec!["/root/.cargo/registry".into()],
            agent_home: None,
            agent_home_mode: AgentHomeMode::Rw,
            user: "host".into(),
            cpus: None,
            memory: None,
            runtime: None,
            pids_limit: 512,
            network: None,
            allow_hosts: Vec::new(),
            proxy_image: None,
        }
    }

    fn run(e: &EnvConfig, user: Option<&str>) -> Vec<String> {
        run_args(e, "img:1", "p", "n", Path::new("/w"), None, user)
    }

    fn value_after<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
        let i = a.iter().position(|x| x == flag)?;
        a.get(i + 1).map(String::as_str)
    }

    #[test]
    fn run_args_always_drop_caps_and_bound_pids() {
        let a = run(&env(Some("i"), None), None);
        assert_eq!(value_after(&a, "--cap-drop"), Some("ALL"));
        assert_eq!(value_after(&a, "--security-opt"), Some("no-new-privileges"));
        assert_eq!(value_after(&a, "--pids-limit"), Some("512"));
        for flag in ["--user", "--cpus", "--memory", "--runtime"] {
            assert!(!a.contains(&flag.to_string()), "{flag} in {a:?}");
        }
    }

    #[test]
    fn each_limit_key_adds_exactly_its_argument() {
        let mut e = env(Some("i"), None);
        e.cpus = Some(2.5);
        e.memory = Some("4g".into());
        e.runtime = Some("runsc".into());
        e.pids_limit = 64;
        let a = run(&e, Some("1000:1000"));
        assert_eq!(value_after(&a, "--cpus"), Some("2.5"));
        assert_eq!(value_after(&a, "--memory"), Some("4g"));
        assert_eq!(value_after(&a, "--runtime"), Some("runsc"));
        assert_eq!(value_after(&a, "--pids-limit"), Some("64"));
        assert_eq!(value_after(&a, "--user"), Some("1000:1000"));
    }

    #[test]
    fn exec_args_carry_the_same_user() {
        let mut c = Container {
            name: "n".into(),
            workdir: "/w".into(),
            user: Some("1000:1000".into()),
            ..Default::default()
        };
        let a = exec_args(&c, &[], "sh", &[]).join(" ");
        assert!(a.contains("--user 1000:1000 n sh"), "{a}");
        c.user = None;
        assert!(!exec_args(&c, &[], "sh", &[]).contains(&"--user".to_string()));
    }

    #[test]
    fn users_resolve_to_none_or_uid_gid() {
        assert_eq!(resolve_user("root").unwrap(), None);
        assert_eq!(
            resolve_user("1000:1001").unwrap().as_deref(),
            Some("1000:1001")
        );
        let h = resolve_user("host").unwrap().unwrap();
        assert!(h
            .split_once(':')
            .is_some_and(|(u, g)| { u.parse::<u32>().is_ok() && g.parse::<u32>().is_ok() }));
    }

    #[test]
    fn a_rejected_runtime_error_carries_dockers_stderr() {
        let e = run_error("img:1", b"docker: unknown or invalid runtime name: nope.\n");
        let m = format!("{e:#}");
        assert!(m.contains("unknown or invalid runtime name: nope"), "{m}");
    }

    #[test]
    fn run_args_mount_the_agent_home() {
        let mut e = env(Some("img:1"), None);
        e.agent_home = Some("/host/claude".into());
        let s = run(&e, None).join(" ");
        assert!(
            s.contains("-v /host/claude:/root/.claude -e HOME=/root"),
            "{s}"
        );
        assert!(!s.contains(":ro") && !s.contains("--tmpfs"), "{s}");
        e.agent_home_mode = AgentHomeMode::Ro;
        let s = run(&e, None).join(" ");
        assert!(s.contains("-v /host/claude:/root/.claude:ro"), "{s}");
    }

    #[test]
    fn a_non_root_user_gets_its_own_writable_home_with_the_login() {
        let mut e = env(Some("img:1"), None);
        e.agent_home = Some("/host/claude".into());
        let s = run(&e, Some("1000:1001")).join(" ");
        assert!(
            s.contains(
                "--tmpfs /home/harn:rw,exec,uid=1000,gid=1001,mode=0700 \
                 -v /host/claude:/home/harn/.claude -e HOME=/home/harn"
            ),
            "{s}"
        );
        assert!(!s.contains("/root/.claude"), "{s}");
        let n = agent_home_note(&e).unwrap();
        assert!(n.contains("/home/harn/.claude"), "{n}");
        e.user = "root".into();
        assert!(agent_home_note(&e).unwrap().contains("/root/.claude"));
        // Without a login to mount, the image's HOME is left alone.
        e.agent_home = None;
        let s = run(&e, Some("1000:1001")).join(" ");
        assert!(!s.contains("HOME=") && !s.contains("--tmpfs"), "{s}");
    }

    #[test]
    fn agent_home_note_names_the_setting_or_the_mount() {
        let mut e = env(Some("img:1"), None);
        assert!(agent_home_note(&e).unwrap().contains("agent_home"));
        e.agent_home = Some("/host/claude".into());
        e.agent_home_mode = AgentHomeMode::Ro;
        let n = agent_home_note(&e).unwrap();
        assert!(n.contains("/host/claude") && n.contains("ro"), "{n}");
    }

    #[test]
    fn start_refuses_a_missing_agent_home_before_calling_docker() {
        let d = tempfile::tempdir().unwrap();
        let mut e = env(Some("img:1"), None);
        let missing = d.path().join("nope");
        e.agent_home = Some(missing.display().to_string());
        let err = start(&e, "p", "b", "n", d.path()).unwrap_err();
        let m = format!("{err:#}");
        assert!(
            m.contains("is not a directory") && m.contains("agent_home"),
            "{m}"
        );
    }

    #[test]
    fn run_args_mount_the_worktree_label_and_share_the_project_cache() {
        let a = run_args(
            &env(Some("img:1"), None),
            "img:1",
            "My App",
            "harn-harn-fix",
            Path::new("/w/fix"),
            None,
            None,
        );
        let s = a.join(" ");
        assert!(s.contains("--name harn-harn-fix"), "{s}");
        assert!(s.contains("--label harn.card=harn-harn-fix"), "{s}");
        assert!(s.contains("--label harn.project=my-app"), "{s}");
        assert!(s.contains("-v /w/fix:/w/fix"), "{s}");
        assert!(
            s.contains("-v harn-cache-my-app-root--cargo-registry:/root/.cargo/registry"),
            "{s}"
        );
        assert!(s.ends_with("-w /w/fix img:1 sleep infinity"), "{s}");
        // Another card of the project mounts the same cache volume.
        assert_eq!(
            cache_volume("My App", "/root/.cargo/registry"),
            cache_volume("my-app", "/root/.cargo/registry")
        );
    }

    #[test]
    fn names_follow_project_and_card() {
        assert_eq!(project_key(Path::new("/code/My App")), "my-app");
        assert_eq!(compose_project("app", "harn/fix-it"), "harn-app-fix-it");
    }

    #[test]
    fn the_image_wins_then_the_devcontainer_decides() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        assert_eq!(
            resolve_image(&env(Some("a:1"), Some(DevContainer::Enabled(true))), r, "p").unwrap(),
            Image::Name("a:1".into())
        );
        assert!(resolve_image(&env(None, Some(DevContainer::Enabled(true))), r, "p").is_err());
        std::fs::create_dir(r.join(".devcontainer")).unwrap();
        std::fs::write(
            r.join(".devcontainer/devcontainer.json"),
            "{\n // base\n \"image\": \"rust:1 // not a comment\" /* x */\n}",
        )
        .unwrap();
        assert_eq!(
            resolve_image(&env(None, Some(DevContainer::Enabled(true))), r, "p").unwrap(),
            Image::Name("rust:1 // not a comment".into())
        );
        std::fs::write(
            r.join("alt.json"),
            "{\"build\": {\"dockerfile\": \"Dockerfile\", \"context\": \"..\"}}",
        )
        .unwrap();
        let got = resolve_image(
            &env(None, Some(DevContainer::Path("alt.json".into()))),
            r,
            "My P",
        )
        .unwrap();
        assert_eq!(
            got,
            Image::Build {
                tag: "harn-devcontainer-my-p".into(),
                dockerfile: r.join("Dockerfile"),
                context: r.join(".."),
            }
        );
        assert_eq!(
            build_args("t", Path::new("/d/F"), Path::new("/d")),
            ["build", "-t", "t", "-f", "/d/F", "/d"]
        );
    }
}
