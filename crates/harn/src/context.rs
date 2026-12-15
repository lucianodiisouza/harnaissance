//! The context pack handed to the agent: the repo's rules file plus the files
//! the task mentions. Mentioned files whose symbols the task names by word
//! are sliced to just those symbols (see [`symbol_slices`]); everything else
//! is packed in full.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::RetrievalConfig;
use crate::index::Symbol;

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

/// The project memory block gets half of the map's budget.
pub const MAX_MEMORY_BYTES: usize = MAX_MAP_BYTES / 2;

/// The project brief is cut at this size.
pub const MAX_BRIEF_BYTES: usize = 16 * 1024;

/// The brief's text, read from `root`, or `None` when the path is unsafe or
/// the file is missing or blank. Cut to [`MAX_BRIEF_BYTES`].
pub fn read_brief(root: &Path, rel: &str) -> Option<String> {
    if !crate::config::valid_brief_path(rel) {
        return None;
    }
    let text = String::from_utf8_lossy(&std::fs::read(root.join(rel)).ok()?).into_owned();
    (!text.trim().is_empty()).then(|| truncate(text, MAX_BRIEF_BYTES))
}

#[derive(Debug, Default)]
pub struct Context {
    /// Repo-relative paths included, in order.
    pub files: Vec<PathBuf>,
    /// Labels of the already-read shared blocks appended by `shared` (e.g.
    /// a group's `context_files`), distinct from `files` since they are not
    /// paths inside `dir`.
    pub shared: Vec<String>,
    /// Slices added because they rank high against the task text.
    pub retrieved: Vec<Retrieved>,
    pub text: String,
}

/// A slice of code put in the pack by retrieval, and why.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Retrieved {
    pub path: PathBuf,
    pub symbol: Option<String>,
    pub score: f64,
    /// The matched task terms.
    pub why: String,
    /// Size of the slice in the pack.
    pub bytes: usize,
}

/// Builds the pack from files under `dir` (the task's worktree).
pub fn build(dir: &Path, task: &str) -> Context {
    build_with(dir, task, &[], &[])
}

/// Like [`build`], adding `extra` repo-relative files (a role's skills)
/// right after the repository map, and `shared` already-read
/// `(label, content)` blocks (e.g. a group's shared docs, which live
/// outside `dir`) at the end of the pack.
pub fn build_with(
    dir: &Path,
    task: &str,
    extra: &[String],
    shared: &[(String, String)],
) -> Context {
    build_full(dir, task, extra, shared, None)
}

/// Like [`build_with`], adding the project `memory` (already read from the
/// project root, not `dir`) as a `.harn/memory.md` block after the repo map
/// and before the extra and mentioned files. It is cut to
/// [`MAX_MEMORY_BYTES`].
pub fn build_full(
    dir: &Path,
    task: &str,
    extra: &[String],
    shared: &[(String, String)],
    memory: Option<&str>,
) -> Context {
    build_brief(dir, task, extra, shared, memory, None)
}

/// Like [`build_full`], adding the project brief (the repo-relative path
/// `brief`, read from `dir`) right after the rules files, before the repo
/// map. A missing or blank file adds nothing. It is cut to
/// [`MAX_BRIEF_BYTES`].
pub fn build_brief(
    dir: &Path,
    task: &str,
    extra: &[String],
    shared: &[(String, String)],
    memory: Option<&str>,
    brief: Option<&str>,
) -> Context {
    build_retrieving(dir, task, extra, shared, memory, brief, None)
}

/// Like [`build_brief`], then adding the best-ranked slices of the repository
/// (see [`crate::retrieve`]) after the mentioned files and before the shared
/// blocks, within `retrieval.max_files` and `retrieval.max_bytes`. Files
/// already in the pack are not repeated. `None` or a disabled config gives
/// the same pack as [`build_brief`]; any failure means no retrieval.
pub fn build_retrieving(
    dir: &Path,
    task: &str,
    extra: &[String],
    shared: &[(String, String)],
    memory: Option<&str>,
    brief: Option<&str>,
    retrieval: Option<&RetrievalConfig>,
) -> Context {
    let retrieval = retrieval.filter(|r| r.enabled);
    let mut paths: Vec<PathBuf> = RULES_FILES
        .iter()
        .map(PathBuf::from)
        .filter(|p| dir.join(p).is_file())
        .collect();
    let brief_path = brief
        .filter(|b| crate::config::valid_brief_path(b))
        .map(PathBuf::from)
        .filter(|p| !paths.contains(p) && read_brief(dir, &p.to_string_lossy()).is_some());
    if let Some(b) = &brief_path {
        paths.push(b.clone());
    }
    let map_path = PathBuf::from(REPO_MAP_FILE);
    if dir.join(&map_path).is_file() && !paths.contains(&map_path) {
        paths.push(map_path.clone());
    }
    let base_len = paths.len();
    let extra = extra
        .iter()
        .map(PathBuf::from)
        .filter(|p| !p.is_absolute() && !p.components().any(|c| c.as_os_str() == ".."));
    let mentioned = mentioned_files(dir, task);
    let mentioned_set: HashSet<&PathBuf> = mentioned.iter().collect();
    for p in extra.chain(mentioned.iter().cloned()) {
        if !paths.contains(&p) {
            paths.push(p);
        }
    }

    let mut index = crate::index::load(dir).unwrap_or_default();
    if retrieval.is_some() && index.files.is_empty() {
        if let Ok((fresh, _)) = crate::index::update(dir) {
            index = fresh;
        }
    }

    let mut ctx = Context::default();
    let mut memory = memory.filter(|m| !m.trim().is_empty());
    let push_memory = |ctx: &mut Context, m: &str| {
        let body = truncate(m.to_string(), MAX_MEMORY_BYTES);
        ctx.text.push_str(&format!(
            "<file path=\"{}\">\n{}\n</file>\n",
            crate::memory::MEMORY_FILE,
            body.trim_end()
        ));
        ctx.files.push(PathBuf::from(crate::memory::MEMORY_FILE));
    };
    for (i, rel) in paths.into_iter().enumerate() {
        if i == base_len {
            if let Some(m) = memory.take() {
                push_memory(&mut ctx, m);
            }
        }
        let Ok(bytes) = std::fs::read(dir.join(&rel)) else {
            continue;
        };
        let max_bytes = if rel == map_path {
            MAX_MAP_BYTES
        } else if Some(&rel) == brief_path.as_ref() {
            MAX_BRIEF_BYTES
        } else {
            MAX_FILE_BYTES
        };
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let sliced = mentioned_set.contains(&rel).then(|| {
            index
                .files
                .iter()
                .find(|f| f.path == rel)
                .and_then(|entry| symbol_slices(&content, &entry.symbols, task))
        });
        let body = truncate(sliced.flatten().unwrap_or(content), max_bytes);
        ctx.text.push_str(&format!(
            "<file path=\"{}\">\n{}\n</file>\n",
            rel.display(),
            body.trim_end()
        ));
        ctx.files.push(rel);
    }
    if let Some(m) = memory.take() {
        push_memory(&mut ctx, m);
    }
    if let Some(r) = retrieval {
        retrieve_into(&mut ctx, dir, task, &index, r);
    }
    for (label, content) in shared {
        let body = truncate(content.clone(), MAX_FILE_BYTES);
        ctx.text.push_str(&format!(
            "<file path=\"{}\">\n{}\n</file>\n",
            label,
            body.trim_end()
        ));
        ctx.shared.push(label.clone());
    }
    ctx
}

/// Appends the top-ranked slices to `ctx`, skipping files it already holds.
fn retrieve_into(
    ctx: &mut Context,
    dir: &Path,
    task: &str,
    index: &crate::index::Index,
    cfg: &RetrievalConfig,
) {
    let hits = crate::retrieve::rank(index, task, cfg.max_files + ctx.files.len());
    let mut left = cfg.max_bytes;
    for hit in hits {
        if ctx.retrieved.len() >= cfg.max_files || left == 0 {
            break;
        }
        if ctx.files.contains(&hit.path) {
            continue;
        }
        let Some(entry) = index.files.iter().find(|f| f.path == hit.path) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(dir.join(&hit.path)) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let terms: Vec<String> = hit.why.split(", ").map(str::to_string).collect();
        let mut body = crate::retrieve::slice(&content, entry, &terms)
            .trim_end()
            .to_string();
        if body.len() > left {
            let mut cut = left;
            while cut > 0 && !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
        }
        if body.is_empty() {
            continue;
        }
        left -= body.len();
        ctx.text.push_str(&format!(
            "<file path=\"{}\">\n[retrieved: matches {}]\n{}\n</file>\n",
            hit.path.display(),
            hit.why,
            body
        ));
        ctx.retrieved.push(Retrieved {
            path: hit.path,
            symbol: hit.symbol.map(|s| s.name),
            score: hit.score,
            why: hit.why,
            bytes: body.len(),
        });
    }
}

/// Truncates `body` to `max_bytes`, at a char boundary, with a marker.
fn truncate(mut body: String, max_bytes: usize) -> String {
    if body.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !body.is_char_boundary(cut) {
            cut -= 1;
        }
        body.truncate(cut);
        body.push_str("\n[... truncated by harn ...]\n");
    }
    body
}

/// Lines in `content` covering the symbols in `symbols` (unsorted; any order)
/// whose name appears as a whole word in `task`. Each matched symbol keeps
/// its leading comment/blank lines (up to a few) and runs to the line before
/// the next symbol in the file, or EOF for the last one; matched slices are
/// concatenated in file order, separated by a `...` marker line.
///
/// Returns `None` when no symbol matches, so the caller falls back to the
/// whole file.
fn symbol_slices(content: &str, symbols: &[Symbol], task: &str) -> Option<String> {
    if symbols.is_empty() {
        return None;
    }
    let mut sorted: Vec<&Symbol> = symbols.iter().collect();
    sorted.sort_by_key(|s| s.line);

    let words: HashSet<&str> = task
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    if !sorted.iter().any(|s| words.contains(s.name.as_str())) {
        return None;
    }

    let lines: Vec<&str> = content.lines().collect();
    const LOOKBACK: usize = 5;

    let mut slices = Vec::new();
    for (i, sym) in sorted.iter().enumerate() {
        if !words.contains(sym.name.as_str()) {
            continue;
        }
        let end = sorted.get(i + 1).map(|n| n.line - 1).unwrap_or(lines.len());
        let mut start = sym.line;
        while start > 1 && sym.line - start < LOOKBACK {
            let prev = lines.get(start - 2).copied().unwrap_or("").trim();
            let is_comment_or_blank =
                prev.is_empty() || prev.starts_with("//") || prev.starts_with('#');
            if !is_comment_or_blank {
                break;
            }
            start -= 1;
        }
        let start_idx = start.saturating_sub(1).min(lines.len());
        let end_idx = end.min(lines.len());
        if start_idx < end_idx {
            slices.push(lines[start_idx..end_idx].join("\n"));
        }
    }
    if slices.is_empty() {
        None
    } else {
        Some(slices.join("\n...\n"))
    }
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
    fn memory_block_sits_after_the_map_and_before_mentions() {
        let d = fixture();
        std::fs::create_dir_all(d.path().join(".harn")).unwrap();
        std::fs::write(d.path().join(REPO_MAP_FILE), "- map").unwrap();
        let plain = build_with(d.path(), "see src/main.rs", &[], &[]);
        assert!(!plain.text.contains(".harn/memory.md"));
        let none = build_full(d.path(), "see src/main.rs", &[], &[], None);
        assert_eq!(none.text, plain.text);
        let ctx = build_full(d.path(), "see src/main.rs", &[], &[], Some("- [command] x"));
        assert!(ctx
            .text
            .contains("<file path=\".harn/memory.md\">\n- [command] x\n</file>"));
        let names: Vec<String> = ctx.files.iter().map(|p| p.display().to_string()).collect();
        assert_eq!(
            names,
            [
                "CLAUDE.md",
                ".harn/index.md",
                ".harn/memory.md",
                "src/main.rs"
            ]
        );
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

    #[test]
    fn shared_blocks_are_appended_labeled_and_truncated() {
        let d = fixture();
        let shared = vec![
            (
                "group/HANDOFF.md".to_string(),
                "shared handoff notes".to_string(),
            ),
            ("group/big.md".to_string(), "b".repeat(MAX_FILE_BYTES + 10)),
        ];
        let ctx = build_with(d.path(), "task", &[], &shared);
        assert_eq!(
            ctx.shared,
            vec!["group/HANDOFF.md".to_string(), "group/big.md".to_string()]
        );
        assert!(ctx
            .text
            .contains("<file path=\"group/HANDOFF.md\">\nshared handoff notes\n</file>"));
        assert!(ctx.text.contains("truncated by harn"));
        // Shared blocks are not worktree-relative files.
        assert!(!ctx.files.iter().any(|f| f.starts_with("group")));
    }

    #[test]
    fn a_missing_shared_file_is_simply_absent_from_the_pack() {
        // `build_with` only assembles blocks already read by the caller, so
        // a shared file that no longer exists is skipped before this point
        // (see `run::shared_context`) and never appears here.
        let d = fixture();
        let ctx = build_with(d.path(), "task", &[], &[]);
        assert!(ctx.shared.is_empty());
    }

    fn write_index(dir: &std::path::Path, index: &crate::index::Index) {
        std::fs::create_dir_all(dir.join(".harn")).unwrap();
        std::fs::write(
            dir.join(".harn/index.json"),
            serde_json::to_string(index).unwrap(),
        )
        .unwrap();
    }

    fn two_fn_index() -> crate::index::Index {
        crate::index::Index {
            files: vec![crate::index::FileEntry {
                path: PathBuf::from("src/lib.rs"),
                hash: "x".into(),
                bytes: 0,
                lines: 6,
                terms: Vec::new(),
                symbols: vec![
                    Symbol {
                        kind: "fn".into(),
                        name: "alpha".into(),
                        line: 1,
                    },
                    Symbol {
                        kind: "fn".into(),
                        name: "beta".into(),
                        line: 5,
                    },
                ],
            }],
        }
    }

    #[test]
    fn a_task_naming_one_symbol_packs_only_that_function() {
        let d = fixture();
        std::fs::write(
            d.path().join("src/lib.rs"),
            "fn alpha() {\n    1\n}\n\nfn beta() {\n    2\n}\n",
        )
        .unwrap();
        write_index(d.path(), &two_fn_index());

        let ctx = build(d.path(), "update fn alpha in src/lib.rs");
        assert!(ctx.text.contains("fn alpha"));
        assert!(!ctx.text.contains("fn beta"));
        assert!(ctx.files.contains(&PathBuf::from("src/lib.rs")));
    }

    #[test]
    fn a_mention_matching_no_symbol_name_packs_the_whole_file() {
        let d = fixture();
        std::fs::write(
            d.path().join("src/lib.rs"),
            "fn alpha() {\n    1\n}\n\nfn beta() {\n    2\n}\n",
        )
        .unwrap();
        write_index(d.path(), &two_fn_index());

        let ctx = build(d.path(), "clean up src/lib.rs");
        assert!(ctx.text.contains("fn alpha"));
        assert!(ctx.text.contains("fn beta"));
    }

    fn retrieval_repo() -> tempfile::TempDir {
        let d = fixture();
        let entry = |path: &str, terms: &[(&str, u32)]| crate::index::FileEntry {
            path: PathBuf::from(path),
            hash: "x".into(),
            bytes: 0,
            lines: 3,
            symbols: Vec::new(),
            terms: terms.iter().map(|(t, c)| (t.to_string(), *c)).collect(),
        };
        std::fs::write(
            d.path().join("src/widget.rs"),
            "fn build() {\n    // widget\n}\n",
        )
        .unwrap();
        std::fs::write(d.path().join("src/other.rs"), "fn other() {}\n").unwrap();
        write_index(
            d.path(),
            &crate::index::Index {
                files: vec![
                    entry("src/widget.rs", &[("widget", 3)]),
                    entry("src/other.rs", &[("other", 2)]),
                    entry("src/main.rs", &[("widget", 1), ("main", 1)]),
                ],
            },
        );
        d
    }

    fn retrieving(d: &Path, task: &str, cfg: &RetrievalConfig) -> Context {
        build_retrieving(d, task, &[], &[], None, None, Some(cfg))
    }

    #[test]
    fn retrieval_adds_the_relevant_file_labelled_and_skips_included_ones() {
        let d = retrieval_repo();
        let cfg = RetrievalConfig::default();
        let ctx = retrieving(d.path(), "rework the widget", &cfg);
        let paths: Vec<_> = ctx.retrieved.iter().map(|r| r.path.clone()).collect();
        assert_eq!(paths[0], PathBuf::from("src/widget.rs"));
        assert!(!paths.contains(&PathBuf::from("src/other.rs")));
        assert!(ctx
            .text
            .contains("<file path=\"src/widget.rs\">\n[retrieved: matches widget]"));
        // A file already in the pack is not repeated.
        let ctx = retrieving(d.path(), "rework the widget in src/widget.rs", &cfg);
        assert!(ctx
            .retrieved
            .iter()
            .all(|r| r.path != Path::new("src/widget.rs")));
        assert_eq!(ctx.text.matches("<file path=\"src/widget.rs\">").count(), 1);
    }

    #[test]
    fn retrieval_respects_the_size_and_file_caps() {
        let d = retrieval_repo();
        let cfg = RetrievalConfig {
            enabled: true,
            max_bytes: 10,
            max_files: 8,
        };
        let ctx = retrieving(d.path(), "rework the widget", &cfg);
        assert!(ctx.retrieved.iter().map(|r| r.bytes).sum::<usize>() <= 10);
        let cfg = RetrievalConfig {
            max_files: 1,
            ..RetrievalConfig::default()
        };
        assert_eq!(
            retrieving(d.path(), "rework the widget", &cfg)
                .retrieved
                .len(),
            1
        );
    }

    #[test]
    fn disabled_retrieval_leaves_the_pack_unchanged() {
        let d = retrieval_repo();
        let off = RetrievalConfig {
            enabled: false,
            ..RetrievalConfig::default()
        };
        let plain = build_full(d.path(), "rework the widget", &[], &[], None);
        let ctx = retrieving(d.path(), "rework the widget", &off);
        assert_eq!(ctx.text, plain.text);
        assert!(ctx.retrieved.is_empty());
    }

    #[test]
    fn a_file_with_no_index_entry_packs_the_whole_file() {
        let d = fixture();
        write_index(d.path(), &crate::index::Index::default());

        let ctx = build(d.path(), "edit Cargo.toml");
        assert!(ctx.text.contains("[package]"));
    }

    #[test]
    fn the_brief_sits_after_the_rules_and_before_the_map() {
        let d = fixture();
        std::fs::create_dir_all(d.path().join(".harn")).unwrap();
        std::fs::create_dir_all(d.path().join("docs")).unwrap();
        std::fs::write(d.path().join(REPO_MAP_FILE), "- map").unwrap();
        std::fs::write(d.path().join("docs/brief.md"), "Hosting: Vercel").unwrap();
        let ctx = build_brief(d.path(), "t", &[], &[], None, Some("docs/brief.md"));
        let at = |n: &str| ctx.text.find(n).unwrap();
        assert!(
            at("CLAUDE.md") < at("docs/brief.md") && at("docs/brief.md") < at(".harn/index.md")
        );
        assert!(ctx.text.contains("Hosting: Vercel"));
        assert!(ctx.files.contains(&PathBuf::from("docs/brief.md")));
    }

    #[test]
    fn a_missing_blank_or_unsafe_brief_adds_nothing() {
        let d = fixture();
        let plain = build_brief(d.path(), "t", &[], &[], None, None).text;
        assert_eq!(
            build_brief(d.path(), "t", &[], &[], None, Some("docs/brief.md")).text,
            plain
        );
        std::fs::create_dir_all(d.path().join("docs")).unwrap();
        std::fs::write(d.path().join("docs/brief.md"), " \n").unwrap();
        assert_eq!(
            build_brief(d.path(), "t", &[], &[], None, Some("docs/brief.md")).text,
            plain
        );
        assert_eq!(
            build_brief(d.path(), "t", &[], &[], None, Some("../x.md")).text,
            plain
        );
    }

    #[test]
    fn an_oversized_brief_is_truncated_and_the_path_is_configurable() {
        let d = fixture();
        std::fs::write(d.path().join("plan.md"), "x".repeat(MAX_BRIEF_BYTES * 2)).unwrap();
        let ctx = build_brief(d.path(), "t", &[], &[], None, Some("plan.md"));
        assert!(ctx.text.contains("truncated by harn"));
        assert!(ctx.text.len() < MAX_BRIEF_BYTES + 1024);
        assert!(ctx.files.contains(&PathBuf::from("plan.md")));
    }
}
