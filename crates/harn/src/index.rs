//! A hash index of the repository: path, blob hash, size and symbols for
//! every tracked or untracked-not-ignored file, stored at
//! `<repo root>/.harn/index.json`. Updating is incremental: a file whose
//! blob hash is unchanged keeps its stored entry without being re-read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::git;

/// Files larger than this are skipped.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    pub kind: String,
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: PathBuf,
    pub hash: String,
    pub bytes: u64,
    pub lines: usize,
    pub symbols: Vec<Symbol>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Index {
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub files: usize,
    pub reread: usize,
    pub symbols: usize,
}

/// Where the index lives for the repo rooted at `root`.
pub fn index_path(root: &Path) -> PathBuf {
    root.join(git::HARN_DIR).join("index.json")
}

pub fn load(root: &Path) -> Result<Index> {
    let Ok(data) = std::fs::read_to_string(index_path(root)) else {
        return Ok(Index::default());
    };
    Ok(serde_json::from_str(&data)?)
}

fn save(root: &Path, index: &Index) -> Result<()> {
    let path = index_path(root);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, serde_json::to_string_pretty(index)?)?;
    Ok(())
}

/// Builds or updates the index for the repo rooted at `root` and writes it
/// back to disk.
pub fn update(root: &Path) -> Result<(Index, Stats)> {
    let mut existing: HashMap<PathBuf, FileEntry> = load(root)?
        .files
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();

    let candidates: Vec<PathBuf> = git::list_files(root)?
        .into_iter()
        .filter(|p| !p.starts_with(git::HARN_DIR))
        .filter(|p| std::fs::metadata(root.join(p)).is_ok_and(|m| m.len() <= MAX_FILE_BYTES))
        .collect();

    let index_hashes = git::index_hashes(root)?;
    let dirty = git::dirty_files(root)?;
    let mut hashes: HashMap<PathBuf, String> = HashMap::new();
    let mut need_hash_object = Vec::new();
    for p in &candidates {
        match index_hashes.get(p) {
            Some(h) if !dirty.contains(p) => {
                hashes.insert(p.clone(), h.clone());
            }
            _ => need_hash_object.push(p.clone()),
        }
    }
    hashes.extend(git::hash_object_batch(root, &need_hash_object)?);

    let mut stats = Stats::default();
    let mut files = Vec::new();
    for p in &candidates {
        let Some(hash) = hashes.get(p) else { continue };
        if let Some(entry) = existing.remove(p) {
            if entry.hash == *hash {
                stats.symbols += entry.symbols.len();
                files.push(entry);
                continue;
            }
        }
        let Ok(bytes) = std::fs::read(root.join(p)) else {
            continue;
        };
        if is_binary(&bytes) {
            continue;
        }
        let content = String::from_utf8_lossy(&bytes);
        let symbols = extract_symbols(p, &content);
        stats.reread += 1;
        stats.symbols += symbols.len();
        files.push(FileEntry {
            path: p.clone(),
            hash: hash.clone(),
            bytes: bytes.len() as u64,
            lines: content.lines().count(),
            symbols,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    stats.files = files.len();

    let index = Index { files };
    save(root, &index)?;
    Ok((index, stats))
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

/// Returns the identifier starting at `s` (after trimming leading
/// whitespace), or `None` if `s` does not start with one.
fn ident_at(s: &str) -> Option<String> {
    let s = s.trim_start();
    let end = s
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    if end == 0 {
        None
    } else {
        Some(s[..end].to_string())
    }
}

/// Skips a leading, possibly generic, `<...>` parameter list.
fn skip_generics(s: &str) -> &str {
    let s = s.trim_start();
    let Some(rest) = s.strip_prefix('<') else {
        return s;
    };
    let mut depth = 1;
    for (i, c) in rest.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return rest[i + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    rest
}

fn strip_prefixes<'a>(mut line: &'a str, prefixes: &[&str]) -> &'a str {
    loop {
        let mut stripped = false;
        for p in prefixes {
            if let Some(rest) = line.strip_prefix(p) {
                line = rest.trim_start();
                stripped = true;
            }
        }
        if !stripped {
            break;
        }
    }
    line
}

const RUST_KEYWORDS: &[&str] = &[
    "fn", "struct", "enum", "trait", "mod", "impl", "const", "type",
];

fn rust_symbol(line: &str) -> Option<Symbol> {
    let rest = strip_prefixes(line.trim_start(), &["pub(crate) ", "pub ", "async "]);
    for kw in RUST_KEYWORDS {
        let Some(after) = rest.strip_prefix(kw) else {
            continue;
        };
        let boundary_ok = after
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || (*kw == "impl" && c == '<'));
        if !boundary_ok {
            continue;
        }
        let name = if *kw == "impl" {
            ident_at(skip_generics(after))
        } else {
            ident_at(after)
        };
        if let Some(name) = name {
            return Some(Symbol {
                kind: kw.to_string(),
                name,
                line: 0,
            });
        }
    }
    None
}

fn ts_symbol(line: &str) -> Option<Symbol> {
    let trimmed = line.trim_start();
    let mut exported = false;
    let mut rest = trimmed;
    if let Some(r) = rest.strip_prefix("export default ") {
        rest = r.trim_start();
        exported = true;
    } else if let Some(r) = rest.strip_prefix("export ") {
        rest = r.trim_start();
        exported = true;
    }

    for kw in ["function", "class", "interface", "type"] {
        if let Some(after) = rest.strip_prefix(kw) {
            if after.starts_with(char::is_whitespace) {
                if let Some(name) = ident_at(after) {
                    return Some(Symbol {
                        kind: kw.to_string(),
                        name,
                        line: 0,
                    });
                }
            }
        }
    }
    if exported {
        if let Some(after) = rest.strip_prefix("const ") {
            if let Some(name) = ident_at(after) {
                return Some(Symbol {
                    kind: "const".to_string(),
                    name,
                    line: 0,
                });
            }
        }
    }
    None
}

fn python_symbol(line: &str) -> Option<Symbol> {
    let trimmed = line.trim_start();
    for kw in ["def", "class"] {
        if let Some(after) = trimmed.strip_prefix(kw) {
            if after.starts_with(char::is_whitespace) {
                if let Some(name) = ident_at(after) {
                    return Some(Symbol {
                        kind: kw.to_string(),
                        name,
                        line: 0,
                    });
                }
            }
        }
    }
    None
}

fn go_symbol(line: &str) -> Option<Symbol> {
    let trimmed = line.trim_start();
    for kw in ["func", "type"] {
        if let Some(after) = trimmed.strip_prefix(kw) {
            if !after.starts_with(char::is_whitespace) {
                continue;
            }
            let after = after.trim_start();
            let name = if kw == "func" && after.starts_with('(') {
                after
                    .find(')')
                    .and_then(|close| ident_at(&after[close + 1..]))
            } else {
                ident_at(after)
            };
            if let Some(name) = name {
                return Some(Symbol {
                    kind: kw.to_string(),
                    name,
                    line: 0,
                });
            }
        }
    }
    None
}

/// Line-based symbol extraction per extension. No parser crates.
pub fn extract_symbols(path: &Path, content: &str) -> Vec<Symbol> {
    let matcher: fn(&str) -> Option<Symbol> = match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust_symbol,
        Some("ts") | Some("tsx") | Some("js") | Some("jsx") => ts_symbol,
        Some("py") => python_symbol,
        Some("go") => go_symbol,
        _ => return Vec::new(),
    };
    content
        .lines()
        .enumerate()
        .filter_map(|(i, line)| {
            matcher(line).map(|mut s| {
                s.line = i + 1;
                s
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::temp_repo;
    use crate::git::{commit_all, repo_root};

    fn syms(path: &str, content: &str) -> Vec<Symbol> {
        extract_symbols(Path::new(path), content)
    }

    #[test]
    fn rust_symbols_cover_prefixes_and_kinds() {
        let content = "\
pub(crate) async fn foo() {}
pub struct Bar {}
enum Baz {}
pub trait Qux {}
mod inner {}
impl<T> Foo<T> {
    pub fn method(&self) {}
}
const N: u32 = 1;
pub(crate) type Alias = u32;
";
        let s = syms("x.rs", content);
        assert_eq!(
            s,
            vec![
                Symbol {
                    kind: "fn".into(),
                    name: "foo".into(),
                    line: 1
                },
                Symbol {
                    kind: "struct".into(),
                    name: "Bar".into(),
                    line: 2
                },
                Symbol {
                    kind: "enum".into(),
                    name: "Baz".into(),
                    line: 3
                },
                Symbol {
                    kind: "trait".into(),
                    name: "Qux".into(),
                    line: 4
                },
                Symbol {
                    kind: "mod".into(),
                    name: "inner".into(),
                    line: 5
                },
                Symbol {
                    kind: "impl".into(),
                    name: "Foo".into(),
                    line: 6
                },
                Symbol {
                    kind: "fn".into(),
                    name: "method".into(),
                    line: 7
                },
                Symbol {
                    kind: "const".into(),
                    name: "N".into(),
                    line: 9
                },
                Symbol {
                    kind: "type".into(),
                    name: "Alias".into(),
                    line: 10
                },
            ]
        );
    }

    #[test]
    fn typescript_symbols() {
        let content = "\
function greet() {}
export class Widget {}
interface Shape {}
export default class App {}
type Id = string;
export const limit = 5;
const local = 1;
";
        let s = syms("x.ts", content);
        assert_eq!(
            s,
            vec![
                Symbol {
                    kind: "function".into(),
                    name: "greet".into(),
                    line: 1
                },
                Symbol {
                    kind: "class".into(),
                    name: "Widget".into(),
                    line: 2
                },
                Symbol {
                    kind: "interface".into(),
                    name: "Shape".into(),
                    line: 3
                },
                Symbol {
                    kind: "class".into(),
                    name: "App".into(),
                    line: 4
                },
                Symbol {
                    kind: "type".into(),
                    name: "Id".into(),
                    line: 5
                },
                Symbol {
                    kind: "const".into(),
                    name: "limit".into(),
                    line: 6
                },
            ]
        );
    }

    #[test]
    fn python_symbols() {
        let content = "def run():\n    pass\nclass Runner:\n    pass\n";
        let s = syms("x.py", content);
        assert_eq!(
            s,
            vec![
                Symbol {
                    kind: "def".into(),
                    name: "run".into(),
                    line: 1
                },
                Symbol {
                    kind: "class".into(),
                    name: "Runner".into(),
                    line: 3
                },
            ]
        );
    }

    #[test]
    fn go_symbols() {
        let content = "func Run() {}\nfunc (r *Runner) Go() {}\ntype Runner struct{}\n";
        let s = syms("x.go", content);
        assert_eq!(
            s,
            vec![
                Symbol {
                    kind: "func".into(),
                    name: "Run".into(),
                    line: 1
                },
                Symbol {
                    kind: "func".into(),
                    name: "Go".into(),
                    line: 2
                },
                Symbol {
                    kind: "type".into(),
                    name: "Runner".into(),
                    line: 3
                },
            ]
        );
    }

    #[test]
    fn unknown_extension_has_no_symbols() {
        assert!(syms("x.txt", "fn foo() {}").is_empty());
    }

    #[test]
    fn update_skips_harn_dir_and_binaries() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        std::fs::create_dir_all(root.join(".harn")).unwrap();
        std::fs::write(root.join(".harn/scratch.txt"), "x\n").unwrap();
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        std::fs::write(root.join("src.rs"), "fn main() {}\n").unwrap();
        commit_all(&root, "add files").unwrap();

        let (index, stats) = update(&root).unwrap();
        let paths: Vec<_> = index.files.iter().map(|f| f.path.clone()).collect();
        assert!(paths.contains(&PathBuf::from("src.rs")));
        assert!(!paths.iter().any(|p| p.starts_with(".harn")));
        assert!(!paths.contains(&PathBuf::from("bin.dat")));
        assert_eq!(stats.reread, 2); // README.md + src.rs
    }

    #[test]
    fn update_is_incremental() {
        let repo = temp_repo();
        let root = repo_root(repo.path()).unwrap();
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
        commit_all(&root, "add a and b").unwrap();

        let (_, first) = update(&root).unwrap();
        assert_eq!(first.reread, 3); // README.md, a.rs, b.rs

        let (_, second) = update(&root).unwrap();
        assert_eq!(second.reread, 0);
        assert_eq!(second.files, 3);

        std::fs::write(root.join("a.rs"), "fn a2() {}\n").unwrap();
        let (index, third) = update(&root).unwrap();
        assert_eq!(third.reread, 1);
        let a = index
            .files
            .iter()
            .find(|f| f.path == Path::new("a.rs"))
            .unwrap();
        assert_eq!(a.symbols[0].name, "a2");

        std::fs::remove_file(root.join("b.rs")).unwrap();
        let (index, fourth) = update(&root).unwrap();
        assert_eq!(fourth.reread, 0);
        assert_eq!(fourth.files, 2);
        assert!(!index.files.iter().any(|f| f.path == Path::new("b.rs")));
    }
}
