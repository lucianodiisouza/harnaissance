//! Checks `evals/bench.toml` and its fixtures: every fixture exists with a
//! `harn.toml`, names are unique, programs are declared in `requires`, and
//! each case's `pass` command fails on the untouched fixture.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn cases() -> Vec<toml::Table> {
    let text = std::fs::read_to_string(repo_root().join("evals/bench.toml")).unwrap();
    let doc: toml::Table = toml::from_str(&text).unwrap();
    doc["case"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_table().unwrap().clone())
        .collect()
}

fn str_of<'a>(case: &'a toml::Table, key: &str) -> &'a str {
    case.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("case {:?} needs a string `{key}`", case.get("name")))
}

fn requires(case: &toml::Table) -> Vec<String> {
    case.get("requires")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
fn the_suite_has_twelve_well_formed_cases() {
    let root = repo_root();
    let cases = cases();
    assert_eq!(cases.len(), 12);
    let mut names = HashSet::new();
    for c in &cases {
        let name = str_of(c, "name");
        assert!(names.insert(name.to_string()), "duplicate case {name}");
        let fixture = root.join(str_of(c, "fixture"));
        assert!(fixture.join("harn.toml").is_file(), "{name}: no harn.toml");
        assert!(
            c.contains_key("request") || c.contains_key("cards"),
            "{name}: needs a request or cards"
        );
        assert!(c["timeout_secs"].as_integer().unwrap() > 0, "{name}");
        let pass = str_of(c, "pass");
        let req = requires(c);
        for prog in ["python3", "npm"] {
            if pass.split_whitespace().any(|w| w == prog) {
                assert!(req.iter().any(|r| r == prog), "{name}: requires {prog}");
            }
        }
    }
    let count = |prefix: &str| names.iter().filter(|n| n.starts_with(prefix)).count();
    assert!(count("rust-") >= 3 && count("ts-") >= 3 && count("py-") >= 3);
}

#[test]
fn card_dependencies_refer_to_earlier_cards() {
    let plan = cases()
        .into_iter()
        .find(|c| str_of(c, "name") == "plan-with-dependencies")
        .unwrap();
    let cards = plan["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 3);
    let ids: Vec<&str> = cards.iter().map(|c| c["id"].as_str().unwrap()).collect();
    let last = cards[2]["depends_on"].as_array().unwrap();
    assert_eq!(last.len(), 2);
    for d in last {
        assert!(ids[..2].contains(&d.as_str().unwrap()));
    }
}

#[test]
fn every_pass_check_fails_on_the_untouched_fixture() {
    let root = repo_root();
    for c in cases() {
        let name = str_of(&c, "name");
        if let Some(missing) = requires(&c).into_iter().find(|p| !available(p)) {
            eprintln!("skipping {name}: {missing} is not installed");
            continue;
        }
        let tmp = tempfile::tempdir().unwrap();
        copy_dir(&root.join(str_of(&c, "fixture")), tmp.path());
        let out = Command::new("sh")
            .arg("-c")
            .arg(str_of(&c, "pass"))
            .current_dir(tmp.path())
            // no network: an `npm install` must fail fast, not retry
            .env("npm_config_offline", "true")
            .env("npm_config_fetch_retries", "0")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{name}: pass succeeds on the untouched fixture"
        );
    }
}
