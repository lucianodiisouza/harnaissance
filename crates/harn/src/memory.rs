//! Project memory: short, curated notes kept in `.harn/memory.md` under the
//! project root and handed to the agent with the context pack, so lessons
//! from past cards are not relearned.
//!
//! The file is markdown, one bullet per entry:
//! `- [kind] text <!-- id=… card=… pinned hits=… t=… -->`. The trailing
//! comment carries what must round-trip; lines that do not parse are skipped.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The memory file, relative to the project root.
pub const MEMORY_FILE: &str = ".harn/memory.md";

/// At most this many entries are kept.
pub const MAX_ENTRIES: usize = 30;
/// The file (as written) stays under this size.
pub const MAX_BYTES: usize = 8 * 1024;
/// Longer entries are cut to this many characters.
pub const MAX_TEXT_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Convention,
    Failure,
    Command,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Convention => "convention",
            Kind::Failure => "failure",
            Kind::Command => "command",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        match s {
            "convention" => Some(Kind::Convention),
            "failure" => Some(Kind::Failure),
            "command" => Some(Kind::Command),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub text: String,
    pub kind: Kind,
    /// Number or id of the card the lesson came from.
    pub card: Option<String>,
    pub pinned: bool,
    pub created_ms: u64,
    pub hits: u32,
}

impl Entry {
    /// A new entry stamped with the current time; its id derives from the text.
    pub fn new(kind: Kind, text: &str, card: Option<&str>) -> Entry {
        let text = clean(text);
        Entry {
            id: id_for(&text),
            text,
            kind,
            card: card.map(|c| c.split_whitespace().collect::<String>()),
            pinned: false,
            created_ms: now_ms(),
            hits: 0,
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn id_for(text: &str) -> String {
    let mut h = DefaultHasher::new();
    normalize(text).hash(&mut h);
    format!("{:08x}", h.finish() as u32)
}

/// One line, no comment markers, at most `MAX_TEXT_CHARS` characters.
fn clean(text: &str) -> String {
    let one = text
        .replace("<!--", "")
        .replace("-->", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    one.chars().take(MAX_TEXT_CHARS).collect()
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn path(root: &Path) -> PathBuf {
    root.join(MEMORY_FILE)
}

fn line_of(e: &Entry) -> String {
    let mut meta = format!("id={}", e.id);
    if let Some(c) = e.card.as_deref().filter(|c| !c.is_empty()) {
        meta.push_str(&format!(" card={c}"));
    }
    if e.pinned {
        meta.push_str(" pinned");
    }
    meta.push_str(&format!(" hits={} t={}", e.hits, e.created_ms));
    format!("- [{}] {} <!-- {meta} -->", e.kind.as_str(), e.text)
}

fn parse_line(line: &str) -> Option<Entry> {
    let rest = line.trim().strip_prefix("- ")?;
    let (body, meta) = match rest.rfind("<!--") {
        Some(i) if rest.trim_end().ends_with("-->") => {
            let m = rest[i + 4..].trim_end().strip_suffix("-->")?;
            (rest[..i].trim(), m)
        }
        _ => (rest.trim(), ""),
    };
    let (kind, text) = match body.strip_prefix('[') {
        Some(r) => {
            let (k, t) = r.split_once(']')?;
            (Kind::parse(k.trim())?, t.trim())
        }
        None => (Kind::Convention, body),
    };
    let text = clean(text);
    if text.is_empty() {
        return None;
    }
    let mut e = Entry {
        id: id_for(&text),
        text,
        kind,
        card: None,
        pinned: false,
        created_ms: 0,
        hits: 0,
    };
    for tok in meta.split_whitespace() {
        match tok.split_once('=') {
            Some(("id", v)) if !v.is_empty() => e.id = v.to_string(),
            Some(("card", v)) if !v.is_empty() => e.card = Some(v.to_string()),
            Some(("hits", v)) => e.hits = v.parse().unwrap_or(0),
            Some(("t", v)) => e.created_ms = v.parse().unwrap_or(0),
            None if tok == "pinned" => e.pinned = true,
            _ => {}
        }
    }
    Some(e)
}

/// The entries in the file, in file order. A missing or empty file is no
/// entries; lines that do not parse are skipped.
pub fn load(root: &Path) -> Vec<Entry> {
    std::fs::read_to_string(path(root))
        .map(|t| t.lines().filter_map(parse_line).collect())
        .unwrap_or_default()
}

/// Writes `entries` as given. No entries removes the file.
pub fn save(root: &Path, entries: &[Entry]) -> Result<()> {
    let p = path(root);
    if entries.is_empty() {
        let _ = std::fs::remove_file(&p);
        return Ok(());
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    let mut out = String::from("# Project memory\n\n");
    for e in entries {
        out.push_str(&line_of(e));
        out.push('\n');
    }
    std::fs::write(&p, out).with_context(|| p.display().to_string())
}

/// Pinned first, then more hits, then newer.
fn rank(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then(b.hits.cmp(&a.hits))
            .then(b.created_ms.cmp(&a.created_ms))
    });
}

/// Ranks `entries` and drops the lowest-ranked ones over the caps. Pinned
/// entries are never dropped.
fn cap(entries: &mut Vec<Entry>) {
    rank(entries);
    let mut bytes = entries.iter().map(|e| line_of(e).len() + 1).sum::<usize>();
    while entries.len() > MAX_ENTRIES || bytes > MAX_BYTES {
        match entries.last() {
            Some(e) if !e.pinned => {
                bytes -= line_of(e).len() + 1;
                entries.pop();
            }
            _ => break,
        }
    }
}

/// Adds `new` entries. One whose text equals (or is contained in) an
/// existing entry's text bumps that entry's `hits` instead. Then the caps
/// are applied and the file saved; returns the entries kept.
pub fn add(root: &Path, new: Vec<Entry>) -> Result<Vec<Entry>> {
    let mut all = load(root);
    for mut e in new {
        e.text = clean(&e.text);
        let n = normalize(&e.text);
        if n.is_empty() {
            continue;
        }
        if let Some(existing) = all.iter_mut().find(|x| normalize(&x.text).contains(&n)) {
            existing.hits += 1;
        } else {
            if all.iter().any(|x| x.id == e.id) {
                e.id = id_for(&format!("{} {}", e.text, e.created_ms));
            }
            all.push(e);
        }
    }
    cap(&mut all);
    save(root, &all)?;
    Ok(all)
}

/// Applies `f` to the entry with `id`; false when there is none.
fn update(root: &Path, id: &str, f: impl FnOnce(&mut Vec<Entry>, usize)) -> Result<bool> {
    let mut all = load(root);
    let Some(i) = all.iter().position(|e| e.id == id) else {
        return Ok(false);
    };
    f(&mut all, i);
    save(root, &all)?;
    Ok(true)
}

pub fn set_pinned(root: &Path, id: &str, pinned: bool) -> Result<bool> {
    update(root, id, |all, i| all[i].pinned = pinned)
}

pub fn edit(root: &Path, id: &str, text: &str) -> Result<bool> {
    let text = clean(text);
    if text.is_empty() {
        return Ok(false);
    }
    update(root, id, |all, i| all[i].text = text)
}

pub fn delete(root: &Path, id: &str) -> Result<bool> {
    update(root, id, |all, i| {
        all.remove(i);
    })
}

/// The entries ranked best first, as markdown bullets, cut at whole entries
/// to fit `max_bytes`. None when there is nothing to show.
pub fn render(root: &Path, max_bytes: usize) -> Option<String> {
    let mut all = load(root);
    rank(&mut all);
    let mut out = String::new();
    for e in &all {
        let line = format!("- [{}] {}\n", e.kind.as_str(), e.text);
        if out.len() + line.len() > max_bytes {
            break;
        }
        out.push_str(&line);
    }
    (!out.is_empty()).then(|| out.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Entry {
        Entry::new(Kind::Convention, text, None)
    }

    #[test]
    fn missing_or_empty_file_is_no_entries() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path()).is_empty());
        assert_eq!(render(d.path(), 1000), None);
        std::fs::create_dir_all(d.path().join(".harn")).unwrap();
        std::fs::write(path(d.path()), "").unwrap();
        assert!(load(d.path()).is_empty());
    }

    #[test]
    fn entries_round_trip_through_the_file() {
        let d = tempfile::tempdir().unwrap();
        let mut a = Entry::new(Kind::Failure, "cargo test needs  --locked", Some("12"));
        a.pinned = true;
        a.hits = 3;
        let b = Entry::new(Kind::Command, "run `make lint`", None);
        save(d.path(), &[a.clone(), b.clone()]).unwrap();
        assert_eq!(load(d.path()), vec![a, b]);
        let text = std::fs::read_to_string(path(d.path())).unwrap();
        assert!(text.contains("- [failure] cargo test needs --locked <!-- id="));
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(".harn")).unwrap();
        std::fs::write(
            path(d.path()),
            "# Project memory\n\nprose\n- [bogus] nope\n- [command\n- \n- [command] ok <!-- id=x hits=zz t=5 -->\n- plain note\n",
        )
        .unwrap();
        let got = load(d.path());
        assert_eq!(got.len(), 2);
        assert_eq!(
            (got[0].id.as_str(), got[0].hits, got[0].created_ms),
            ("x", 0, 5)
        );
        assert_eq!(got[1].text, "plain note");
    }

    #[test]
    fn add_dedupes_and_bumps_hits() {
        let d = tempfile::tempdir().unwrap();
        add(d.path(), vec![entry("Use  the Lockfile for builds")]).unwrap();
        let all = add(
            d.path(),
            vec![entry("use the lockfile for builds"), entry("the lockfile")],
        )
        .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].hits, 2);
        assert_eq!(load(d.path()).len(), 1);
    }

    #[test]
    fn caps_drop_the_lowest_ranked_and_keep_pinned() {
        let d = tempfile::tempdir().unwrap();
        let mut batch = Vec::new();
        let mut pinned = entry("pinned note zero");
        pinned.pinned = true;
        pinned.created_ms = 1;
        batch.push(pinned);
        let mut hot = entry("hot note");
        hot.hits = 5;
        hot.created_ms = 2;
        batch.push(hot);
        for i in 0..MAX_ENTRIES + 5 {
            let mut e = entry(&format!("filler note number {i}"));
            e.created_ms = 10 + i as u64;
            batch.push(e);
        }
        let all = add(d.path(), batch).unwrap();
        assert_eq!(all.len(), MAX_ENTRIES);
        assert_eq!(all[0].text, "pinned note zero");
        assert_eq!(all[1].text, "hot note");
        // The oldest low-hit fillers went first.
        assert!(!all.iter().any(|e| e.text == "filler note number 0"));
        assert!(all.iter().any(|e| e.text == "filler note number 34"));
    }

    #[test]
    fn byte_cap_applies_and_long_text_is_truncated() {
        let d = tempfile::tempdir().unwrap();
        let long = "x".repeat(1000);
        let mut batch = Vec::new();
        for i in 0..MAX_ENTRIES {
            batch.push(entry(&format!("{i} {long}")));
        }
        let all = add(d.path(), batch).unwrap();
        assert!(all.iter().all(|e| e.text.chars().count() <= MAX_TEXT_CHARS));
        assert!(std::fs::metadata(path(d.path())).unwrap().len() as usize <= MAX_BYTES + 32);
        assert!(all.len() < MAX_ENTRIES);
    }

    #[test]
    fn pin_edit_and_delete_by_id() {
        let d = tempfile::tempdir().unwrap();
        let all = add(d.path(), vec![entry("one"), entry("two")]).unwrap();
        let id = all[0].id.clone();
        assert!(set_pinned(d.path(), &id, true).unwrap());
        assert!(load(d.path()).iter().any(|e| e.id == id && e.pinned));
        assert!(edit(d.path(), &id, "uno").unwrap());
        assert!(load(d.path()).iter().any(|e| e.text == "uno"));
        assert!(delete(d.path(), &id).unwrap());
        assert_eq!(load(d.path()).len(), 1);
        assert!(!delete(d.path(), "nope").unwrap());
    }

    #[test]
    fn render_ranks_and_fits_the_budget_at_whole_entries() {
        let d = tempfile::tempdir().unwrap();
        let mut hot = entry("hot");
        hot.hits = 4;
        let mut pin = entry("pinned");
        pin.pinned = true;
        let cold = entry("cold cold cold");
        save(d.path(), &[cold, hot, pin]).unwrap();
        let all = render(d.path(), 1000).unwrap();
        let lines: Vec<&str> = all.lines().collect();
        assert_eq!(lines[0], "- [convention] pinned");
        assert_eq!(lines[1], "- [convention] hot");
        let budget = lines[0].len() + lines[1].len() + 2;
        let fit = render(d.path(), budget).unwrap();
        assert_eq!(fit.lines().count(), 2);
        assert_eq!(render(d.path(), 3), None);
    }
}
