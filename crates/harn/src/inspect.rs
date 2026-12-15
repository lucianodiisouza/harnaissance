//! What harn sees in a repository before it is added: the stacks it can
//! check (Rust, Node, Python, Go, at the root or one folder down), the rules
//! files agents will read, and a `harn.toml` to start from. No model involved:
//! it reads manifests and lockfiles only.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{config, context, git};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stack {
    /// "Rust", "Node", "Python" or "Go".
    pub name: String,
    /// Folder relative to the repo root; empty for the root itself.
    pub dir: String,
    /// What gave it away, e.g. "Cargo.toml" or "package.json + pnpm-lock.yaml".
    pub hint: String,
    pub checks: Vec<String>,
    pub fixes: Vec<String>,
    /// The Node package manager ("npm", "pnpm", ...); empty for other stacks.
    #[serde(skip)]
    pub pm: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub root: PathBuf,
    /// The folder name, the default project name.
    pub name: String,
    pub stacks: Vec<Stack>,
    /// Rules files at the root, in the order agents get them.
    pub rules: Vec<String>,
    /// Files harn would index (tracked, or untracked and not ignored).
    pub files: usize,
    pub has_toml: bool,
    /// The repo's own harn.toml when it has one, else the proposal.
    pub toml: String,
}

/// Folders never looked into for a nested project.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    ".git",
    ".harn",
];

pub fn inspect(path: &Path) -> Result<Found> {
    let root = git::repo_root(path)
        .with_context(|| format!("{} is not inside a git repository", path.display()))?;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let mut stacks = detect(&root, "");
    if let Ok(entries) = std::fs::read_dir(&root) {
        let mut dirs: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.') && !SKIP_DIRS.contains(&n.as_str()))
            .collect();
        dirs.sort();
        for d in dirs {
            stacks.extend(detect(&root, &d));
        }
    }
    let rules = context::RULES_FILES
        .iter()
        .filter(|f| root.join(f).is_file())
        .map(|f| f.to_string())
        .collect();
    let files = git::list_files(&root)?
        .into_iter()
        .filter(|p| !p.starts_with(git::HARN_DIR))
        .count();
    let toml_path = root.join(config::FILE_NAME);
    let (has_toml, toml) = match std::fs::read_to_string(&toml_path) {
        Ok(t) => (true, t),
        Err(_) => (false, propose_toml(&stacks)),
    };
    Ok(Found {
        root,
        name,
        stacks,
        rules,
        files,
        has_toml,
        toml,
    })
}

/// The stacks whose manifest sits in `root/dir`.
fn detect(root: &Path, dir: &str) -> Vec<Stack> {
    let at = root.join(dir);
    let has = |f: &str| at.join(f).is_file();
    let read = |f: &str| std::fs::read_to_string(at.join(f)).unwrap_or_default();
    let mut out = Vec::new();
    let mut push = |name: &str, hint: String, checks: Vec<String>, fixes: Vec<String>, pm: &str| {
        out.push(Stack {
            name: name.into(),
            dir: dir.into(),
            hint,
            checks,
            fixes,
            pm: pm.into(),
        })
    };

    if has("Cargo.toml") {
        push(
            "Rust",
            "Cargo.toml".into(),
            vec![
                "cargo build".into(),
                "cargo clippy --all-targets -- -D warnings".into(),
                "cargo test".into(),
            ],
            vec!["cargo fmt".into()],
            "",
        );
    }

    if has("package.json") {
        let pkg: serde_json::Value =
            serde_json::from_str(&read("package.json")).unwrap_or_default();
        let scripts = pkg.get("scripts").and_then(|s| s.as_object());
        let script = |n: &str| scripts.and_then(|s| s.get(n)).and_then(|v| v.as_str());
        let (pm, lock) = [
            ("pnpm", "pnpm-lock.yaml"),
            ("yarn", "yarn.lock"),
            ("bun", "bun.lock"),
            ("bun", "bun.lockb"),
            ("npm", "package-lock.json"),
        ]
        .into_iter()
        .find(|(_, l)| has(l))
        .map(|(p, l)| (p, Some(l)))
        .unwrap_or(("npm", None));
        let run = |s: &str| format!("{pm} run {s}");
        let mut checks = Vec::new();
        if script("typecheck").is_some() {
            checks.push(run("typecheck"));
        } else if has("tsconfig.json") {
            checks.push(format!(
                "{} tsc --noEmit",
                if pm == "npm" { "npx" } else { pm }
            ));
        }
        if script("lint").is_some() {
            checks.push(run("lint"));
        }
        // npm init writes a test script that only fails.
        if script("test").is_some_and(|t| !t.contains("no test specified")) {
            checks.push(format!("{pm} test"));
        }
        if checks.is_empty() && script("build").is_some() {
            checks.push(run("build"));
        }
        let fixes = script("format")
            .map(|_| vec![run("format")])
            .unwrap_or_default();
        let hint = match lock {
            Some(l) => format!("package.json + {l}"),
            None => "package.json".into(),
        };
        push("Node", hint, checks, fixes, pm);
    }

    let py = if has("pyproject.toml") {
        Some("pyproject.toml")
    } else if has("requirements.txt") {
        Some("requirements.txt")
    } else {
        None
    };
    if let Some(manifest) = py {
        let text = read(manifest) + &read("requirements-dev.txt");
        let ruff = text.contains("ruff") || has("ruff.toml");
        let mut checks = Vec::new();
        if ruff {
            checks.push("ruff check .".into());
        }
        if text.contains("pytest") || at.join("tests").is_dir() {
            checks.push("pytest -q".into());
        }
        let fixes = if ruff {
            vec!["ruff format .".into()]
        } else {
            vec![]
        };
        push("Python", manifest.into(), checks, fixes, "");
    }

    if has("go.mod") {
        push(
            "Go",
            "go.mod".into(),
            vec![
                "go build ./...".into(),
                "go vet ./...".into(),
                "go test ./...".into(),
            ],
            vec!["gofmt -w .".into()],
            "",
        );
    }
    out
}

/// The checks and fixes of `stacks`; commands of a stack in a subfolder run
/// from it (`cd web && …`).
fn commands(stacks: &[Stack]) -> (Vec<String>, Vec<String>) {
    let scoped = |dir: &str, cmd: &str| {
        if dir.is_empty() {
            cmd.to_string()
        } else {
            format!("cd {dir} && {cmd}")
        }
    };
    let all = |pick: fn(&Stack) -> &Vec<String>| -> Vec<String> {
        stacks
            .iter()
            .flat_map(|s| pick(s).iter().map(|c| scoped(&s.dir, c)))
            .collect()
    };
    (all(|s| &s.checks), all(|s| &s.fixes))
}

/// Checks harn proposes for a project that has none, kept under `.harn/`
/// until a person accepts them (or autopilot applies them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub checks: Vec<String>,
    pub fixes: Vec<String>,
}

const PROPOSAL_FILE: &str = "proposed-checks.json";

fn proposal_path(root: &Path) -> PathBuf {
    root.join(git::HARN_DIR).join(PROPOSAL_FILE)
}

/// Looks at the project again and stores the checks of the stacks it finds.
/// None (and nothing stored) while no stack gives any.
pub fn propose_checks(root: &Path) -> Result<Option<Proposal>> {
    let (checks, fixes) = commands(&inspect(root)?.stacks);
    if checks.is_empty() {
        clear_proposal(root);
        return Ok(None);
    }
    let proposal = Proposal { checks, fixes };
    let path = proposal_path(root);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&proposal)?)?;
    Ok(Some(proposal))
}

pub fn load_proposal(root: &Path) -> Option<Proposal> {
    serde_json::from_str(&std::fs::read_to_string(proposal_path(root)).ok()?).ok()
}

pub fn clear_proposal(root: &Path) {
    let _ = std::fs::remove_file(proposal_path(root));
}

/// `text` (a harn.toml) with `checks` and `fixes` set from `p`; every other
/// key and comment stays.
pub fn apply_proposal(text: &str, p: &Proposal) -> Result<String> {
    use toml_edit::{Array, DocumentMut};
    let mut doc: DocumentMut = text.parse().context("invalid harn.toml")?;
    let arr = |v: &[String]| v.iter().map(String::as_str).collect::<Array>();
    doc["checks"] = toml_edit::value(arr(&p.checks));
    doc["fixes"] = toml_edit::value(arr(&p.fixes));
    Ok(doc.to_string())
}

/// Writes the stored proposal into the project's harn.toml and clears it.
/// Returns what was applied, or None when there was no proposal.
pub fn accept_proposal(root: &Path) -> Result<Option<Proposal>> {
    let Some(p) = load_proposal(root) else {
        return Ok(None);
    };
    let path = root.join(config::FILE_NAME);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, apply_proposal(&text, &p)?)?;
    clear_proposal(root);
    Ok(Some(p))
}

/// Read-only git, plus the build tool of each stack found.
fn allowed_tools(stacks: &[Stack]) -> Vec<String> {
    let mut rules: Vec<String> = [
        "git status",
        "git diff",
        "git log",
        "git show",
        "git merge-tree",
        "git rev-list",
        "git merge-base",
        "git branch --list",
        "git ls-files",
    ]
    .iter()
    .map(|c| format!("Bash({c} *)"))
    .collect();
    let mut add = |c: &str| {
        let r = format!("Bash({c} *)");
        if !rules.contains(&r) {
            rules.push(r);
        }
    };
    for s in stacks {
        match s.name.as_str() {
            "Rust" => add("cargo"),
            "Node" if s.pm == "npm" || s.pm.is_empty() => {
                add("npm");
                add("npx");
            }
            "Node" => add(&s.pm),
            _ => {}
        }
    }
    rules
}

/// A starting harn.toml for `stacks`. Commands of a stack in a subfolder run
/// from it (`cd web && …`). Without any stack the checks are left empty, and
/// the comment says so: an agent's work then passes as soon as it ends.
pub fn propose_toml(stacks: &[Stack]) -> String {
    let list = |v: Vec<String>| {
        if v.is_empty() {
            "[]".to_string()
        } else {
            let items: Vec<String> = v.iter().map(|c| format!("  {},", toml_str(c))).collect();
            format!("[\n{}\n]", items.join("\n"))
        }
    };
    let (checks, fixes) = commands(stacks);
    let note = if checks.is_empty() {
        "# No build, lint or test command found. Add the ones that must pass,\n\
         # or every card goes to Review as soon as the agent stops.\n"
    } else {
        "# Every check must pass before a card reaches Review.\n"
    };
    format!(
        "{note}checks = {}\n\n# Run before the checks, to format what the agent wrote.\nfixes = {}\n\n\
         # How many times the agent gets the errors back.\nmax_attempts = 3\n\n\
         # Commands the agent may run without asking. Read-only git is safe anywhere.\n\
         [agent]\nallowed_tools = {}\n",
        list(checks),
        list(fixes),
        list(allowed_tools(stacks)),
    )
}

fn toml_str(s: &str) -> String {
    toml_edit::Value::from(s).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (p, text) in files {
            let path = d.path().join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(d.path())
            .status()
            .unwrap();
        d
    }

    #[test]
    fn rust_root_and_node_subfolder() {
        let d = repo(&[
            ("Cargo.toml", "[package]\nname = \"x\""),
            ("CLAUDE.md", "rules"),
            (
                "web/package.json",
                r#"{"scripts": {"build": "vite build", "test": "echo \"Error: no test specified\" && exit 1", "format": "prettier -w ."}}"#,
            ),
            ("web/tsconfig.json", "{}"),
            ("web/pnpm-lock.yaml", ""),
            ("node_modules/a/package.json", "{}"),
        ]);
        let f = inspect(d.path()).unwrap();
        let names: Vec<(&str, &str)> = f
            .stacks
            .iter()
            .map(|s| (s.name.as_str(), s.dir.as_str()))
            .collect();
        assert_eq!(names, [("Rust", ""), ("Node", "web")]);
        assert_eq!(f.stacks[1].checks, ["pnpm tsc --noEmit"]);
        assert_eq!(f.stacks[1].hint, "package.json + pnpm-lock.yaml");
        assert_eq!(f.rules, ["CLAUDE.md"]);
        assert!(!f.has_toml);
        assert!(
            f.toml.contains("\"cd web && pnpm tsc --noEmit\""),
            "{}",
            f.toml
        );
        assert!(
            f.toml.contains("\"cd web && pnpm run format\""),
            "{}",
            f.toml
        );
        let cfg = config::Config::parse(&f.toml).unwrap();
        assert_eq!(cfg.checks.len(), 4);
        assert_eq!(cfg.fixes, ["cargo fmt", "cd web && pnpm run format"]);
    }

    #[test]
    fn node_scripts_python_and_an_existing_toml() {
        let d = repo(&[(
            "package.json",
            r#"{"scripts": {"typecheck": "tsc", "lint": "eslint .", "test": "vitest run"}}"#,
        )]);
        let f = inspect(d.path()).unwrap();
        assert_eq!(
            f.stacks[0].checks,
            ["npm run typecheck", "npm run lint", "npm test"]
        );

        let d = repo(&[
            ("pyproject.toml", "[tool.ruff]\n"),
            ("tests/test_a.py", ""),
            ("harn.toml", "checks = [\"make\"]\n"),
        ]);
        let f = inspect(d.path()).unwrap();
        assert_eq!(f.stacks[0].checks, ["ruff check .", "pytest -q"]);
        assert!(f.has_toml);
        assert_eq!(f.toml, "checks = [\"make\"]\n");
    }

    #[test]
    fn nothing_found_leaves_checks_empty_and_says_so() {
        let d = repo(&[("notes.txt", "hi")]);
        let f = inspect(d.path()).unwrap();
        assert!(f.stacks.is_empty());
        assert_eq!(f.files, 1);
        assert!(f.toml.contains("No build, lint or test command found"));
        assert!(config::Config::parse(&f.toml).unwrap().checks.is_empty());
    }

    #[test]
    fn proposes_checks_and_applies_them_keeping_other_keys() {
        let d = repo(&[("harn.toml", "max_attempts = 5\n"), ("Cargo.toml", "")]);
        let p = propose_checks(d.path()).unwrap().expect("a Rust stack");
        assert!(p.checks.contains(&"cargo test".to_string()));
        assert_eq!(load_proposal(d.path()), Some(p.clone()));
        let out = apply_proposal("# note\nmax_attempts = 5\n", &p).unwrap();
        assert!(out.starts_with("# note\n"));
        let c = config::Config::parse(&out).unwrap();
        assert_eq!(c.checks, p.checks);
        assert_eq!(c.fixes, p.fixes);
        assert_eq!(c.max_attempts, 5);
        accept_proposal(d.path()).unwrap().unwrap();
        assert!(load_proposal(d.path()).is_none());
        let text = std::fs::read_to_string(d.path().join("harn.toml")).unwrap();
        assert_eq!(config::Config::parse(&text).unwrap().checks, p.checks);

        let none = repo(&[("README.md", "x")]);
        assert!(propose_checks(none.path()).unwrap().is_none());
        assert!(load_proposal(none.path()).is_none());
    }

    #[test]
    fn proposed_allowed_tools_follow_the_stacks() {
        let tools = |files: &[(&str, &str)]| {
            let d = repo(files);
            let f = inspect(d.path()).unwrap();
            config::Config::parse(&f.toml).unwrap().agent.allowed_tools
        };
        let git = "Bash(git log *)".to_string();
        let none = tools(&[("notes.txt", "hi")]);
        assert!(none.contains(&git) && none.contains(&"Bash(git ls-files *)".to_string()));
        assert!(!none
            .iter()
            .any(|r| r.contains("cargo") || r.contains("npm")));
        let rust = tools(&[("Cargo.toml", "")]);
        assert!(rust.contains(&"Bash(cargo *)".to_string()) && rust.contains(&git));
        assert!(!rust.contains(&"Bash(npm *)".to_string()));
        let node = tools(&[("package.json", "{}")]);
        assert!(node.contains(&"Bash(npm *)".to_string()));
        assert!(node.contains(&"Bash(npx *)".to_string()));
        assert!(!node.contains(&"Bash(cargo *)".to_string()));
        let pnpm = tools(&[("package.json", "{}"), ("pnpm-lock.yaml", "")]);
        assert!(pnpm.contains(&"Bash(pnpm *)".to_string()));
        let both = tools(&[("Cargo.toml", ""), ("web/package.json", "{}")]);
        for r in ["Bash(cargo *)", "Bash(npm *)", "Bash(npx *)"] {
            assert!(both.contains(&r.to_string()), "{r}");
        }
    }
}
