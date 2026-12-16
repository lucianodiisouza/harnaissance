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
fn cap(entries: &mut Vec<Entry>, max_entries: usize) {
    rank(entries);
    let mut bytes = entries.iter().map(|e| line_of(e).len() + 1).sum::<usize>();
    while entries.len() > max_entries || bytes > MAX_BYTES {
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
    add_capped(root, new, MAX_ENTRIES)
}

/// Like [`add`], keeping at most `max_entries` entries.
pub fn add_capped(root: &Path, new: Vec<Entry>, max_entries: usize) -> Result<Vec<Entry>> {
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
    cap(&mut all, max_entries);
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

/// The heading promoted lessons are collected under in `AGENTS.md`.
pub const LEARNED_HEADING: &str = "## Learned";

/// `doc` with `- text` under a `## Learned` heading: the heading is created
/// at the end when missing, and a bullet already there is not repeated.
pub fn merge_learned(doc: &str, text: &str) -> String {
    let bullet = format!("- {}", text.trim());
    let lines: Vec<&str> = doc.lines().collect();
    let Some(h) = lines.iter().position(|l| l.trim_end() == LEARNED_HEADING) else {
        let mut out = doc.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        return format!("{out}{LEARNED_HEADING}\n\n{bullet}\n");
    };
    let end = lines[h + 1..]
        .iter()
        .position(|l| l.starts_with('#'))
        .map_or(lines.len(), |i| h + 1 + i);
    if lines[h + 1..end].iter().any(|l| l.trim_end() == bullet) {
        return doc.to_string();
    }
    // After the section's last non-blank line.
    let at = (h + 1..end)
        .rev()
        .find(|&i| !lines[i].trim().is_empty())
        .map_or(h + 1, |i| i + 1);
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    if at == h + 1 {
        out.insert(at, String::new());
        out.insert(at + 1, bullet);
    } else {
        out.insert(at, bullet);
    }
    out.join("\n") + "\n"
}

/// Moves entry `id` into `AGENTS.md` under `## Learned` (the file is created
/// when missing) and out of memory. Returns the file's path, or None when
/// there is no such entry. The file is only edited, not committed.
pub fn promote(root: &Path, id: &str) -> Result<Option<PathBuf>> {
    let Some(e) = load(root).into_iter().find(|e| e.id == id) else {
        return Ok(None);
    };
    let file = root.join("AGENTS.md");
    let doc = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
    };
    std::fs::write(&file, merge_learned(&doc, &e.text))
        .with_context(|| format!("writing {}", file.display()))?;
    delete(root, id)?;
    Ok(Some(file))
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

/// The marker the distilling agent ends its answer with, followed by JSON.
pub const LESSONS_MARKER: &str = "LESSONS:";
/// At most this many lessons come out of one card.
pub const MAX_LESSONS: usize = 3;
/// The input handed to the agent stays under this many characters.
const MAX_INPUT_CHARS: usize = 6000;
/// The distilling step is given this long, at most.
const DISTILL_TIMEOUT_MINUTES: u64 = 5;

/// What a card's run logs hold worth learning from.
#[derive(Debug, Default, PartialEq)]
pub struct Evidence {
    /// Failed checks: the command and its (compressed) output.
    pub failed: Vec<(String, String)>,
    /// What the reviewer asked to change.
    pub comments: Vec<String>,
    /// Check commands that passed.
    pub passed: Vec<String>,
}

impl Evidence {
    /// Reads the `attempt` and `review` events of the run logs `events` came from.
    pub fn from_events(events: &[serde_json::Value]) -> Evidence {
        let mut ev = Evidence::default();
        let push_unique = |list: &mut Vec<String>, s: String| {
            if !list.contains(&s) {
                list.push(s);
            }
        };
        for e in events {
            match e["event"].as_str() {
                Some("attempt") => {
                    for c in e["checks"].as_array().into_iter().flatten() {
                        let command = c["command"].as_str().unwrap_or("").to_string();
                        if command.is_empty() {
                            continue;
                        }
                        if c["ok"].as_bool() == Some(true) {
                            push_unique(&mut ev.passed, command);
                        } else {
                            let out = crate::compress::compress(c["errors"].as_str().unwrap_or(""));
                            ev.failed.push((command, out));
                        }
                    }
                }
                Some("review") => {
                    for c in e["comments"].as_array().into_iter().flatten() {
                        if let Some(c) = c.as_str().filter(|c| !c.starts_with("reviewer error:")) {
                            push_unique(&mut ev.comments, c.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
        ev
    }

    /// The compact input for the agent; None when there is nothing to learn
    /// (no failed check and no review comment).
    pub fn input(&self) -> Option<String> {
        if self.failed.is_empty() && self.comments.is_empty() {
            return None;
        }
        let mut out = String::new();
        if !self.failed.is_empty() {
            out.push_str("Checks that failed:\n");
            for (cmd, errs) in &self.failed {
                out.push_str(&format!("- `{cmd}`\n{}\n", errs.trim()));
            }
        }
        if !self.comments.is_empty() {
            out.push_str("\nReviewer comments:\n");
            for c in &self.comments {
                out.push_str(&format!("- {c}\n"));
            }
        }
        if !self.passed.is_empty() {
            out.push_str("\nCommands that passed:\n");
            for c in &self.passed {
                out.push_str(&format!("- `{c}`\n"));
            }
        }
        Some(out.chars().take(MAX_INPUT_CHARS).collect())
    }
}

/// Reads `LESSONS: {"lessons": [{"kind": "...", "text": "..."}]}` from the
/// agent's reply (the last marker wins). Extra text is ignored, at most
/// [`MAX_LESSONS`] come back, and garbage is no lessons.
pub fn parse_lessons(reply: &str) -> Vec<(Kind, String)> {
    #[derive(serde::Deserialize)]
    struct L {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        text: String,
    }
    #[derive(serde::Deserialize)]
    struct R {
        #[serde(default)]
        lessons: Vec<L>,
    }
    let Some(r) = crate::planner::parse_marked::<R>(reply, LESSONS_MARKER) else {
        return Vec::new();
    };
    r.lessons
        .into_iter()
        .filter_map(|l| {
            let text = clean(&l.text);
            (!text.is_empty())
                .then(|| (Kind::parse(l.kind.trim()).unwrap_or(Kind::Convention), text))
        })
        .take(MAX_LESSONS)
        .collect()
}

pub fn distill_system_prompt() -> String {
    format!(
        "You are running under harn (Harnaissance), an orchestrator for coding agents.\n\
         A card has just landed. Below are the failed checks, the reviewer's comments and \
         the commands that passed during its runs. Distill at most {MAX_LESSONS} lessons \
         worth keeping in the project's memory so the same mistakes are not repeated.\n\
         - Each lesson is one short sentence, with a kind: \"convention\" (a rule the \
         reviewer enforced), \"failure\" (the cause of a failed check and how to avoid it) \
         or \"command\" (a command that works).\n\
         - Drop one-off details: the file names of this card, specific values, what the \
         card was about. Keep only what applies to future cards.\n\
         - Fewer lessons, or none, is better than a weak one.\n\
         End your answer with one line: {LESSONS_MARKER} followed by JSON, \
         {{\"lessons\": [{{\"kind\": \"convention\", \"text\": \"...\"}}]}}."
    )
}

/// Distills lessons from the run logs `runs` (file names in `.harn/runs/`) of
/// card `number` into the memory file under `root`, and returns the lessons
/// found. Does nothing, without calling the agent, when memory is off or the
/// card had no failed check and no review comment.
pub fn distill(
    root: &Path,
    cfg: &crate::config::Config,
    number: u64,
    runs: &[String],
) -> Result<Vec<(Kind, String)>> {
    if !cfg.memory.enabled {
        return Ok(Vec::new());
    }
    let mut events = Vec::new();
    for name in runs {
        if !crate::runs::valid_log_name(name) {
            continue;
        }
        if let Ok(mut e) = crate::runs::read_jsonl(&crate::runs::runs_dir(root).join(name)) {
            events.append(&mut e);
        }
    }
    let Some(input) = Evidence::from_events(&events).input() else {
        return Ok(Vec::new());
    };
    let mut dcfg = cfg.for_agent("reviewer")?;
    dcfg.agent.timeout_minutes = dcfg.agent.timeout_minutes.min(DISTILL_TIMEOUT_MINUTES);
    let system = distill_system_prompt();
    let req = crate::agent::Request {
        prompt: &input,
        system: &system,
        resume: None,
        approver: None,
    };
    let res = crate::agent::run(root, &dcfg.agent, &req, &mut |_| {})?;
    anyhow::ensure!(!res.is_error, "distilling failed: {}", res.result);
    let lessons = parse_lessons(&res.result);
    if !lessons.is_empty() {
        let card = number.to_string();
        let new = lessons
            .iter()
            .map(|(k, t)| Entry::new(*k, t, Some(&card)))
            .collect();
        add_capped(root, new, cfg.memory.max_entries)?;
    }
    Ok(lessons)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lessons_reads_the_marked_json_and_caps_at_three() {
        let reply = "Thinking...\nLESSONS: {\"lessons\": [\
            {\"kind\": \"failure\", \"text\": \"a\"}, {\"kind\": \"command\", \"text\": \"b\"}, \
            {\"kind\": \"nope\", \"text\": \"c\"}, {\"kind\": \"failure\", \"text\": \"d\"}, \
            {\"kind\": \"failure\", \"text\": \"  \"}]}\nthanks";
        let l = parse_lessons(reply);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0], (Kind::Failure, "a".to_string()));
        assert_eq!(l[2].0, Kind::Convention);
    }

    #[test]
    fn parse_lessons_returns_nothing_on_garbage() {
        assert!(parse_lessons("").is_empty());
        assert!(parse_lessons("no marker {\"lessons\": []}").is_empty());
        assert!(parse_lessons("LESSONS: not json").is_empty());
        assert!(parse_lessons("LESSONS: {\"lessons\": 5}").is_empty());
    }

    #[test]
    fn parse_lessons_ignores_the_marker_inside_a_lesson() {
        let reply = "LESSONS: {\"lessons\": [{\"kind\": \"failure\", \
                     \"text\": \"End with LESSONS: {...} on its own line\"}]}";
        let l = parse_lessons(reply);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].0, Kind::Failure);
    }

    #[test]
    fn a_card_with_nothing_to_learn_skips_the_agent() {
        let ok = serde_json::json!({"event": "attempt", "checks": [{"command": "cargo test", "ok": true, "errors": ""}]});
        assert_eq!(
            Evidence::from_events(std::slice::from_ref(&ok)).input(),
            None
        );
        let failed = serde_json::json!({"event": "attempt", "checks": [{"command": "cargo test", "ok": false, "errors": "error: boom"}]});
        let input = Evidence::from_events(&[failed, ok]).input().unwrap();
        assert!(input.contains("cargo test") && input.contains("boom"));

        // No agent is started: this command does not exist, so a call would fail.
        let d = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.agent.command = "/nonexistent/agent".into();
        let dir = crate::runs::runs_dir(d.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.jsonl"),
            "{\"event\":\"attempt\",\"checks\":[{\"command\":\"x\",\"ok\":true,\"errors\":\"\"}]}\n",
        )
        .unwrap();
        let got = distill(d.path(), &cfg, 1, &["a.jsonl".to_string()]).unwrap();
        assert!(got.is_empty());
        assert!(load(d.path()).is_empty());
    }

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
    fn merge_learned_creates_the_heading() {
        assert_eq!(merge_learned("", "use x"), "## Learned\n\n- use x\n");
        assert_eq!(
            merge_learned("# Rules\n\n- a\n", "use x"),
            "# Rules\n\n- a\n\n## Learned\n\n- use x\n"
        );
    }

    #[test]
    fn merge_learned_appends_inside_its_section() {
        let doc = "# R\n\n## Learned\n\n- one\n\n## Other\n\n- z\n";
        assert_eq!(
            merge_learned(doc, "two"),
            "# R\n\n## Learned\n\n- one\n- two\n\n## Other\n\n- z\n"
        );
        assert_eq!(
            merge_learned("## Learned\n", "two"),
            "## Learned\n\n- two\n"
        );
    }

    #[test]
    fn merge_learned_is_idempotent() {
        let once = merge_learned("# R\n", "use x");
        assert_eq!(merge_learned(&once, "use x"), once);
        let twice = merge_learned(&once, "use y");
        assert_eq!(merge_learned(&twice, "use y"), twice);
    }

    #[test]
    fn promote_moves_the_entry_into_agents_md() {
        let d = tempfile::tempdir().unwrap();
        let all = add(d.path(), vec![entry("one"), entry("two")]).unwrap();
        let id = all[0].text.clone();
        let id = all.iter().find(|e| e.text == id).unwrap().id.clone();
        let file = promote(d.path(), &id).unwrap().unwrap();
        assert_eq!(file, d.path().join("AGENTS.md"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("## Learned\n\n- "));
        assert_eq!(load(d.path()).len(), 1);
        assert_eq!(promote(d.path(), &id).unwrap(), None);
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
