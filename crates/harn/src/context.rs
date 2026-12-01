//! The context pack handed to the agent: the repo's rules file plus the files
//! the task mentions. Simple on purpose; the hash index comes later.

use std::path::{Path, PathBuf};

/// Rules files, in order of preference. All that exist are included.
pub const RULES_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md", "INDEX.md", "index.md"];

/// The generated repository map (see `harn::index`), included right after
/// the rules files so the agent doesn't `cat`/`ls`/`grep` to find what it
/// already shows.
pub const REPO_MAP_FILE: &str = ".harn/index.md";

/// Files larger than this are truncated in the pack.
pub const MAX_FILE_BYTES: usize = 64 * 1024;

/// The repository map is truncated at a smaller size: it's meant to stay
/// compact, and a huge map is a sign something went wrong with generation.
pub const MAX_MAP_BYTES: usize = 32 * 1024;

#[derive(Debug, Default)]
pub struct Context {
    /// Repo-relative paths included, in order.
    pub files: Vec<PathBuf>,
    pub text: String,
}

/// Builds the pack from files under `dir` (the task's worktree).
pub fn build(dir: &Path, task: &str) -> Context {
    build_with(dir, task, &[])
}

/// Like [`build`], adding `extra` repo-relative files (a role's skills) right
/// after the repository map.
pub fn build_with(dir: &Path, task: &str, extra: &[String]) -> Context {
    let mut paths: Vec<PathBuf> = RULES_FILES
        .iter()
        .map(PathBuf::from)
        .filter(|p| dir.join(p).is_file())
        .collect();
    let map_path = PathBuf::from(REPO_MAP_FILE);
    if dir.join(&map_path).is_file() && !paths.contains(&map_path) {
        paths.push(map_path.clone());
    }
    let extra = extra
        .iter()
        .map(PathBuf::from)
        .filter(|p| !p.is_absolute() && !p.components().any(|c| c.as_os_str() == ".."));
    for p in extra.chain(mentioned_files(dir, task)) {
        if !paths.contains(&p) {
            paths.push(p);
        }
    }

    let mut ctx = Context::default();
    for rel in paths {
        let Ok(bytes) = std::fs::read(dir.join(&rel)) else {
            continue;
        };
        let max_bytes = if rel == map_path {
            MAX_MAP_BYTES
        } else {
            MAX_FILE_BYTES
        };
        let mut body = String::from_utf8_lossy(&bytes[..bytes.len().min(max_bytes)]).into_owned();
        if bytes.len() > max_bytes {
            body.push_str("\n[... truncated by harn ...]\n");
        }
        ctx.text.push_str(&format!(
            "<file path=\"{}\">\n{}\n</file>\n",
            rel.display(),
            body.trim_end()
        ));
        ctx.files.push(rel);
    }
    ctx
}

/// Words in the task that name an existing file under `dir`, e.g. `src/main.rs`
/// or `` `Cargo.toml` ``. Paths outside `dir` are ignored.
pub fn mentioned_files(dir: &Path, task: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for word in task.split_whitespace() {
        let w = word.trim_matches(|c: char| "`'\"()[]{}<>,;:!?".contains(c));
        let w = w.trim_end_matches('.');
        let w = w.strip_prefix("./").unwrap_or(w);
        if w.is_empty() || !(w.contains('/') || w.contains('.')) {
            continue;
        }
        let rel = PathBuf::from(w);
        if rel.is_absolute() || rel.components().any(|c| c.as_os_str() == "..") {
            continue;
        }
        if dir.join(&rel).is_file() && !found.contains(&rel) {
            found.push(rel);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("CLAUDE.md"), "be nice").unwrap();
        std::fs::write(d.path().join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[package]").unwrap();
        d
    }

    #[test]
    fn finds_mentioned_files_with_punctuation() {
        let d = fixture();
        let files = mentioned_files(
            d.path(),
            "edit `src/main.rs`, then ./Cargo.toml. Ignore foo.rs and ../x",
        );
        assert_eq!(
            files,
            vec![PathBuf::from("src/main.rs"), PathBuf::from("Cargo.toml")]
        );
    }

    #[test]
    fn pack_has_rules_first_then_mentions_without_duplicates() {
        let d = fixture();
        let ctx = build(d.path(), "see CLAUDE.md and src/main.rs");
        assert_eq!(
            ctx.files,
            vec![PathBuf::from("CLAUDE.md"), PathBuf::from("src/main.rs")]
        );
        assert!(ctx
            .text
            .contains("<file path=\"CLAUDE.md\">\nbe nice\n</file>"));
    }

    #[test]
    fn repo_map_comes_right_after_rules_files() {
        let d = fixture();
        std::fs::create_dir_all(d.path().join(".harn")).unwrap();
        std::fs::write(d.path().join(".harn/index.md"), "- src/main.rs (1 lines)").unwrap();
        let ctx = build(d.path(), "see src/main.rs");
        assert_eq!(
            ctx.files,
            vec![
                PathBuf::from("CLAUDE.md"),
                PathBuf::from(".harn/index.md"),
                PathBuf::from("src/main.rs"),
            ]
        );
        assert!(ctx
            .text
            .contains("<file path=\".harn/index.md\">\n- src/main.rs (1 lines)\n</file>"));
    }

    #[test]
    fn truncates_big_files() {
        let d = fixture();
        std::fs::write(d.path().join("big.txt"), "a".repeat(MAX_FILE_BYTES + 10)).unwrap();
        let ctx = build(d.path(), "big.txt");
        assert!(ctx.text.contains("truncated by harn"));
    }
}
