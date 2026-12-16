//! Hosts a card's container was denied: listed under `egress` by the card's
//! denials, and allowed from the card into `.harn/allow.toml`, which resumes
//! a blocked card. Runs against a fake `docker` that runs `exec`s on the host
//! and answers the proxy's access log itself.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use harn::serve::App;
use serde_json::{json, Value};
use tiny_http::Method;

fn sh(dir: &Path, cmd: &str) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{cmd}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn call(app: &App, method: Method, url: &str, body: Value) -> Value {
    let (code, v) = app.handle(&method, url, &body.to_string());
    assert_eq!(code, 200, "{method} {url}: {v}");
    v
}

fn wait_until(app: &App, url: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let t = call(app, Method::Get, url, json!(null));
        if done(&t) {
            return t;
        }
        assert!(Instant::now() < deadline, "timed out: {t}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_denied_host_is_listed_and_allowing_it_resumes_the_card() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    // The agent writes the wrong word, so the card fails on its checks.
    let agent = d.path().join("fake-agent");
    std::fs::write(
        &agent,
        "#!/bin/sh\necho broken > done.txt\n\
         echo '{\"type\":\"result\",\"is_error\":false,\"result\":\"blocked\",\"session_id\":\"s1\",\"usage\":{}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(
        bin.join("docker"),
        "#!/bin/sh\n\
         if [ \"$1\" = exec ]; then\n\
           shift\n\
           while [ $# -gt 0 ]; do\n\
             case \"$1\" in\n\
               -w) cd \"$2\" || exit 1; shift 2 ;;\n\
               -e) export \"$2\"; shift 2 ;;\n\
               --user) shift 2 ;;\n\
               *) break ;;\n\
             esac\n\
           done\n\
           case \"$1\" in\n\
             *-proxy)\n\
               echo '1700000000.100 172.18.0.2 CONNECT api.anthropic.com:443 TCP_TUNNEL/200'\n\
               echo '1700000000.200 172.18.0.2 CONNECT example.com:443 TCP_DENIED/403'\n\
               echo '1700000000.300 172.18.0.2 CONNECT example.com:443 TCP_DENIED/403'\n\
               exit 0 ;;\n\
           esac\n\
           shift\n\
           exec \"$@\"\n\
         fi\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("docker"), std::fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: this test binary has only this test, and it reads docker from PATH.
    unsafe {
        std::env::set_var(
            "PATH",
            format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
        )
    };
    std::fs::write(
        repo.join("harn.toml"),
        format!(
            "checks = [\"grep -q fixed done.txt\"]\nfixes = []\nmax_attempts = 1\n\
             [review]\nenabled = false\n[agent]\ncommand = \"{}\"\n\
             [env]\nimage = \"img:1\"\nuser = \"root\"\nnetwork = \"allowlist\"\n\
             allow_hosts = [\"api.anthropic.com\"]\n",
            agent.display()
        ),
    )
    .unwrap();
    sh(
        &repo,
        "git init -q -b main && git config user.email t@e.com && git config user.name t \
               && git config commit.gpgsign false && git add -A && git commit -qm init",
    );
    let app = App::new(d.path().join("home"));
    call(
        &app,
        Method::Post,
        "/api/projects",
        json!({ "path": repo, "name": "Demo" }),
    );
    let t = call(
        &app,
        Method::Post,
        "/api/tasks",
        json!({ "project": "demo", "title": "the card" }),
    );
    let card = format!("/api/tasks/{}", t["id"].as_str().unwrap());
    call(&app, Method::Patch, &card, json!({ "column": "ready" }));
    assert_eq!(app.tick().unwrap(), 1);
    let failed = wait_until(&app, &card, |t| t["column"] != "running");
    assert_eq!(failed["column"], "failed", "{failed}");

    let denials = call(&app, Method::Get, &format!("{card}/denials"), json!(null));
    assert_eq!(
        denials["egress"],
        json!([{ "host": "example.com", "count": 2 }]),
        "{denials}"
    );

    let r = call(
        &app,
        Method::Post,
        &format!("{card}/allow-host"),
        json!({ "host": "example.com" }),
    );
    assert_eq!(r["host"], "example.com");
    let saved = std::fs::read_to_string(repo.join(".harn/allow.toml")).unwrap();
    assert!(
        saved.contains("[env]") && saved.contains("allow_hosts = [\"example.com\"]"),
        "{saved}"
    );
    assert_eq!(r["task"]["column"], "ready");
    assert_eq!(r["task"]["branch"], failed["branch"]);
    let note = "example.com is now allowed; continue where you stopped.";
    assert_eq!(r["task"]["feedback"], note);
    let chat = call(&app, Method::Get, &format!("{card}/chat"), json!(null)).to_string();
    assert!(chat.contains(note), "{chat}");
    let cfg = harn::config::Config::load(&repo).unwrap();
    assert_eq!(
        cfg.env.unwrap().allow_hosts,
        ["api.anthropic.com", "example.com"]
    );

    // A bad host is refused and nothing is written.
    let (code, _) = app.handle(
        &Method::Post,
        &format!("{card}/allow-host"),
        &json!({ "host": "https://evil.test" }).to_string(),
    );
    assert_eq!(code, 400);
}
