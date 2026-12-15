//! A cheap, non-agent guess at the files a card will change, so the
//! same-files rule can hold cards that would conflict.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use crate::{context, index};

/// Most files one prediction returns.
const MAX_TOUCHES: usize = 8;
/// Shortest symbol name matched without backticks, to skip words like `new`.
const MIN_PLAIN_NAME: usize = 4;

/// Files named in `title` and `body`, plus files whose indexed symbols are
/// named there (in backticks, or a plain word naming an `fn`, `struct`,
/// `enum` or `trait`). Sorted, deduplicated, at most 8; empty when nothing
/// matches.
pub fn touches(repo_root: &Path, title: &str, body: &str) -> Vec<String> {
    let text = format!("{title}\n{body}");
    let mut found: BTreeSet<String> = context::mentioned_files(repo_root, &text)
        .into_iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    let (plain, ticked) = words(&text);
    if !plain.is_empty() || !ticked.is_empty() {
        if let Ok(idx) = index::load(repo_root) {
            for f in &idx.files {
                let hit = f.symbols.iter().any(|s| {
                    ticked.contains(s.name.as_str())
                        || (matches!(s.kind.as_str(), "fn" | "struct" | "enum" | "trait")
                            && s.name.len() >= MIN_PLAIN_NAME
                            && plain.contains(s.name.as_str()))
                });
                if hit {
                    found.insert(f.path.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    found.into_iter().take(MAX_TOUCHES).collect()
}

/// Identifier words of `text`.
fn idents(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

/// Identifier words of `text`, and the subset written between backticks.
fn words(text: &str) -> (HashSet<&str>, HashSet<&str>) {
    let plain = idents(text).collect();
    let ticked = text
        .split('`')
        .skip(1)
        .step_by(2)
        .flat_map(idents)
        .collect();
    (plain, ticked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{FileEntry, Index, Symbol};
    use std::path::PathBuf;

    fn repo(files: &[&str], symbols: &[(&str, &str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for f in files {
            let p = dir.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x\n").unwrap();
        }
        let mut idx = Index::default();
        for (path, kind, name) in symbols {
            idx.files.push(FileEntry {
                path: PathBuf::from(path),
                hash: String::new(),
                bytes: 1,
                lines: 1,
                symbols: vec![Symbol {
                    kind: (*kind).into(),
                    name: (*name).into(),
                    line: 1,
                }],
                terms: vec![],
            });
        }
        let path = index::index_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_string(&idx).unwrap()).unwrap();
        dir
    }

    #[test]
    fn a_named_file_is_predicted() {
        let d = repo(&["src/a.rs", "src/b.rs"], &[]);
        assert_eq!(
            touches(d.path(), "Fix", "change `src/b.rs` and src/a.rs please"),
            vec!["src/a.rs", "src/b.rs"]
        );
    }

    #[test]
    fn a_named_symbol_resolves_through_the_index() {
        let d = repo(
            &[],
            &[
                ("src/x.rs", "fn", "pick_ready"),
                ("src/y.rs", "fn", "other"),
            ],
        );
        assert_eq!(touches(d.path(), "Tweak pick_ready", ""), vec!["src/x.rs"]);
        let d = repo(&[], &[("src/z.rs", "const", "LIMIT")]);
        assert!(touches(d.path(), "raise LIMIT", "").is_empty());
        assert_eq!(touches(d.path(), "raise `LIMIT`", ""), vec!["src/z.rs"]);
    }

    #[test]
    fn the_list_is_capped_at_eight() {
        let names: Vec<String> = (0..12).map(|i| format!("f{i:02}.rs")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let d = repo(&refs, &[]);
        let got = touches(d.path(), "", &names.join(" "));
        assert_eq!(got.len(), 8);
        assert_eq!(got[0], "f00.rs");
    }

    #[test]
    fn nothing_matching_gives_an_empty_list() {
        let d = repo(&["a.rs"], &[("a.rs", "fn", "alpha_beta")]);
        assert!(touches(d.path(), "Do something", "unrelated words").is_empty());
    }
}
