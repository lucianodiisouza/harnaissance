//! Lexical retrieval: ranks the files and symbols of the repo index by BM25
//! against a card's text. Uses the per-file terms stored in the index; no
//! embeddings and no network.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::index::{tokens, FileEntry, Index, Symbol};

const K1: f64 = 1.2;
const B: f64 = 0.75;
/// Query tokens shorter than this are dropped.
const MIN_TERM: usize = 3;
/// Lines of the file head returned when no symbol matches.
const HEAD_LINES: usize = 40;
/// Comment/blank lines kept above a symbol.
const LOOKBACK: usize = 5;

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "are", "was", "not", "but", "have", "has",
    "had", "into", "when", "then", "than", "its", "can", "will", "should", "would", "could",
    "each", "any", "all", "use", "uses", "used", "using", "new", "add", "make", "get", "set",
    "also", "does", "only", "step", "task", "card",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: PathBuf,
    /// The symbol sharing the most terms with the query, if any.
    pub symbol: Option<Symbol>,
    pub score: f64,
    /// The matched query terms, e.g. `"bm25, index"`.
    pub why: String,
}

/// Query terms: tokenized like the index, minus stopwords and short tokens,
/// deduplicated in order.
fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    tokens(query)
        .into_iter()
        .filter(|t| t.chars().count() >= MIN_TERM && !STOPWORDS.contains(&t.as_str()))
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

/// The best `limit` files for `query` by BM25, most relevant first. Ties are
/// broken by path, so the order is deterministic.
pub fn rank(index: &Index, query: &str, limit: usize) -> Vec<Hit> {
    let terms = query_terms(query);
    if terms.is_empty() || index.files.is_empty() || limit == 0 {
        return Vec::new();
    }
    let n = index.files.len() as f64;
    let lens: Vec<f64> = index
        .files
        .iter()
        .map(|f| f.terms.iter().map(|(_, c)| *c as f64).sum())
        .collect();
    let avg = (lens.iter().sum::<f64>() / n).max(1.0);

    let docs: Vec<HashMap<&str, u32>> = index
        .files
        .iter()
        .map(|f| f.terms.iter().map(|(t, c)| (t.as_str(), *c)).collect())
        .collect();
    let idf: Vec<f64> = terms
        .iter()
        .map(|t| {
            let df = docs.iter().filter(|d| d.contains_key(t.as_str())).count() as f64;
            (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
        })
        .collect();

    let mut hits = Vec::new();
    for (i, file) in index.files.iter().enumerate() {
        let mut score = 0.0;
        let mut matched = Vec::new();
        for (t, idf) in terms.iter().zip(&idf) {
            if let Some(&tf) = docs[i].get(t.as_str()) {
                let tf = tf as f64;
                score += idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * lens[i] / avg));
                matched.push(t.clone());
            }
        }
        if score > 0.0 {
            hits.push(Hit {
                path: file.path.clone(),
                symbol: best_symbol(file, &terms),
                score,
                why: matched.join(", "),
            });
        }
    }
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });
    hits.truncate(limit);
    hits
}

/// How many of `terms` appear in the symbol's name.
fn overlap(sym: &Symbol, terms: &[String]) -> usize {
    let name: HashSet<String> = tokens(&sym.name).into_iter().collect();
    terms.iter().filter(|t| name.contains(*t)).count()
}

fn best_symbol(file: &FileEntry, terms: &[String]) -> Option<Symbol> {
    file.symbols
        .iter()
        .map(|s| (overlap(s, terms), s))
        .filter(|(o, _)| *o > 0)
        .min_by_key(|(o, s)| (std::cmp::Reverse(*o), s.line))
        .map(|(_, s)| s.clone())
}

/// The lines of the symbols of `file` that match `hit_terms` (each with its
/// leading comments, up to the line before the next symbol), joined by `...`
/// lines. Falls back to the first lines of the file when none match.
pub fn slice(content: &str, file: &FileEntry, hit_terms: &[String]) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut sorted: Vec<&Symbol> = file.symbols.iter().collect();
    sorted.sort_by_key(|s| s.line);

    let mut slices = Vec::new();
    for (i, sym) in sorted.iter().enumerate() {
        if overlap(sym, hit_terms) == 0 || sym.line == 0 {
            continue;
        }
        let end = sorted
            .get(i + 1)
            .map(|n| n.line.saturating_sub(1))
            .unwrap_or(lines.len());
        let mut start = sym.line;
        while start > 1 && sym.line - start < LOOKBACK {
            let prev = lines.get(start - 2).copied().unwrap_or("").trim();
            if !(prev.is_empty() || prev.starts_with("//") || prev.starts_with('#')) {
                break;
            }
            start -= 1;
        }
        let (a, b) = (
            start.saturating_sub(1).min(lines.len()),
            end.min(lines.len()),
        );
        if a < b {
            slices.push(lines[a..b].join("\n"));
        }
    }
    if slices.is_empty() {
        lines[..HEAD_LINES.min(lines.len())].join("\n")
    } else {
        slices.join("\n...\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::temp_repo;
    use crate::git::{commit_all, repo_root};
    use crate::index;

    fn file(path: &str, symbols: &[(&str, usize)], terms: &[(&str, u32)]) -> FileEntry {
        FileEntry {
            path: PathBuf::from(path),
            hash: "h".into(),
            bytes: 0,
            lines: 10,
            symbols: symbols
                .iter()
                .map(|(n, l)| Symbol {
                    kind: "fn".into(),
                    name: n.to_string(),
                    line: *l,
                })
                .collect(),
            terms: terms.iter().map(|(t, c)| (t.to_string(), *c)).collect(),
        }
    }

    #[test]
    fn a_path_match_outranks_a_body_less_file() {
        let idx = Index {
            files: vec![
                file("src/other.rs", &[], &[("src", 3), ("other", 3), ("rs", 3)]),
                file(
                    "src/billing.rs",
                    &[],
                    &[("src", 3), ("billing", 3), ("rs", 3)],
                ),
            ],
        };
        let hits = rank(&idx, "fix the billing flow", 5);
        assert_eq!(hits[0].path, PathBuf::from("src/billing.rs"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].why, "billing");
    }

    #[test]
    fn symbol_names_match_camel_and_snake_case_by_plain_words() {
        let idx = Index {
            files: vec![file(
                "a.rs",
                &[("parseRateLimit", 1), ("load_user_settings", 5)],
                &[
                    ("parse", 3),
                    ("rate", 3),
                    ("limit", 3),
                    ("load", 3),
                    ("user", 3),
                ],
            )],
        };
        let hits = rank(&idx, "rate limit parsing", 5);
        assert_eq!(hits[0].symbol.as_ref().unwrap().name, "parseRateLimit");
        let hits = rank(&idx, "load user", 5);
        assert_eq!(hits[0].symbol.as_ref().unwrap().name, "load_user_settings");
    }

    #[test]
    fn empty_query_or_index_gives_no_hits() {
        let idx = Index {
            files: vec![file("a.rs", &[], &[("alpha", 1)])],
        };
        assert!(rank(&idx, "", 5).is_empty());
        assert!(rank(&idx, "the of it", 5).is_empty());
        assert!(rank(&Index::default(), "alpha", 5).is_empty());
    }

    #[test]
    fn ranking_is_stable_with_ties_by_path() {
        let idx = Index {
            files: vec![
                file("b.rs", &[], &[("alpha", 2)]),
                file("a.rs", &[], &[("alpha", 2)]),
            ],
        };
        let first = rank(&idx, "alpha", 5);
        assert_eq!(first, rank(&idx, "alpha", 5));
        assert_eq!(first[0].path, PathBuf::from("a.rs"));
        assert_eq!(rank(&idx, "alpha", 1).len(), 1);
    }

    #[test]
    fn incremental_update_changes_only_the_edited_files_terms() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        std::fs::write(root.join("a.rs"), "fn alpha() {}\n").unwrap();
        std::fs::write(root.join("b.rs"), "fn beta() {}\n").unwrap();
        commit_all(&root, "add").unwrap();
        let (before, _) = index::update(&root).unwrap();

        std::fs::write(root.join("a.rs"), "fn gamma() {}\n").unwrap();
        let (after, stats) = index::update(&root).unwrap();
        assert_eq!(stats.reread, 1);
        let terms = |i: &Index, p: &str| {
            i.files
                .iter()
                .find(|f| f.path == std::path::Path::new(p))
                .unwrap()
                .terms
                .clone()
        };
        assert_ne!(terms(&before, "a.rs"), terms(&after, "a.rs"));
        assert_eq!(terms(&before, "b.rs"), terms(&after, "b.rs"));
        assert_eq!(rank(&after, "gamma", 3)[0].path, PathBuf::from("a.rs"));
    }

    #[test]
    fn slice_cuts_matching_symbols_with_comments_or_falls_back_to_the_head() {
        let content = "fn other() {}\n// Loads settings.\nfn load_settings() {\n}\nfn last() {}\n";
        let f = file(
            "a.rs",
            &[("other", 1), ("load_settings", 3), ("last", 5)],
            &[],
        );
        let s = slice(content, &f, &["settings".to_string()]);
        assert_eq!(s, "// Loads settings.\nfn load_settings() {\n}");
        let s = slice(content, &f, &["nomatch".to_string()]);
        assert_eq!(s, content.trim_end());
    }
}
