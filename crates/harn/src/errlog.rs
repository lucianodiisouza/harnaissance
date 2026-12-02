//! harn's own error log: every failure of the server itself (a failed
//! update build, a worker error, an HTTP 500, a panic, an error in the web
//! app) is grouped by a fingerprint in `~/.harn/errors.json`. `harn serve`
//! files each new group as a card on the board of harn's own project, so the
//! agents fix harn's bugs like any other card; a group that comes back after
//! its card is Done gets a new card.
//!
//! The log also keeps the last server lines in memory, for the Logs page.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// Groups kept; the least recently seen go first.
const MAX_GROUPS: usize = 300;
/// Server lines kept in memory.
const MAX_LINES: usize = 1000;
/// Longest detail kept per group.
const MAX_DETAIL: usize = 16 * 1024;

/// One kind of failure and how often it happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// The fingerprint: source plus the message with numbers blanked.
    pub id: String,
    /// `update`, `worker`, `http`, `panic`, `web`, `push`…
    pub source: String,
    pub message: String,
    /// The latest occurrence's detail: build output, stack, request.
    pub detail: String,
    pub count: u64,
    pub first_at: u64,
    pub last_at: u64,
    /// The card filed for it, while there is one.
    #[serde(default)]
    pub card: Option<String>,
    /// When `card` was filed; an occurrence after that on a Done card files
    /// a new one.
    #[serde(default)]
    pub filed_at: Option<u64>,
    /// Never file a card for it.
    #[serde(default)]
    pub muted: bool,
}

/// Where new error groups go: the column (`off` files no card) and the
/// project (default: the one registered at the checkout harn runs from).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardSettings {
    /// `off`, `backlog` or `ready`.
    pub column: String,
    pub project: Option<String>,
}

impl Default for CardSettings {
    fn default() -> Self {
        Self {
            column: "backlog".into(),
            project: None,
        }
    }
}

/// A line the server printed.
#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub at: u64,
    /// `info` or `error`.
    pub level: &'static str,
    pub text: String,
}

pub struct Log {
    path: PathBuf,
    groups: Mutex<()>,
    lines: Mutex<VecDeque<Line>>,
}

static LOG: OnceLock<Log> = OnceLock::new();

/// Sets the folder `errors.json` lives in. The first call wins.
pub fn init(home: &Path) {
    let _ = LOG.set(Log::new(home));
}

/// The log [`init`] set up, if any.
pub fn get() -> Option<&'static Log> {
    LOG.get()
}

/// Prints `text` to stderr and keeps it for the Logs page.
pub fn info(text: impl Into<String>) {
    let text = text.into();
    eprintln!("harn serve: {text}");
    if let Some(l) = get() {
        l.push_line("info", text);
    }
}

/// Prints and records a failure. `message` is one line; `detail` the rest.
pub fn error(source: &str, message: &str, detail: &str) {
    eprintln!("harn serve: {source}: {message}");
    if let Some(l) = get() {
        l.push_line("error", format!("{source}: {message}"));
        if let Err(e) = l.record(source, message, detail, now()) {
            eprintln!("harn serve: cannot write the error log: {e:#}");
        }
    }
}

/// Records an `anyhow` error: its first line is the message.
pub fn error_of(source: &str, e: &anyhow::Error) {
    let text = format!("{e:#}");
    let (message, detail) = split(&text);
    error(source, message, detail);
}

/// The first line, and everything after it.
pub fn split(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.split_once('\n') {
        Some((m, d)) => (m.trim(), d.trim()),
        None => (text, ""),
    }
}

/// Records panics too, then lets the default hook print them.
pub fn hook_panics() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into());
        let at = info
            .location()
            .map(|l| format!("at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture();
        error("panic", &msg, &format!("{at}\n\n{bt}"));
        prev(info);
    }));
}

fn now() -> u64 {
    crate::runlog::now_ms() as u64
}

/// Blanks what changes between occurrences of the same failure: numbers
/// and hex ids.
pub fn fingerprint(source: &str, message: &str, detail: &str) -> String {
    // Build output's first error lines tell one failure from another.
    let errors: Vec<&str> = detail
        .lines()
        .filter(|l| l.to_lowercase().contains("error"))
        .take(3)
        .collect();
    let mut key = format!("{source}\n{message}\n{}", errors.join("\n")).to_lowercase();
    key = key
        .chars()
        .map(|c| if c.is_ascii_digit() { '#' } else { c })
        .collect();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

impl Log {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("errors.json"),
            groups: Mutex::new(()),
            lines: Mutex::new(VecDeque::new()),
        }
    }

    fn push_line(&self, level: &'static str, text: String) {
        let mut l = self.lines.lock().unwrap();
        if l.len() >= MAX_LINES {
            l.pop_front();
        }
        l.push_back(Line {
            at: now(),
            level,
            text,
        });
    }

    /// The last server lines, oldest first.
    pub fn lines(&self) -> Vec<Line> {
        self.lines.lock().unwrap().iter().cloned().collect()
    }

    fn read(&self) -> Vec<Group> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn write(&self, groups: &[Group]) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(groups)?)?;
        std::fs::rename(tmp, &self.path)?;
        Ok(())
    }

    pub fn card_settings(&self) -> CardSettings {
        std::fs::read_to_string(self.path.with_file_name("error-cards.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_card_settings(&self, s: &CardSettings) -> Result<()> {
        if !matches!(s.column.as_str(), "off" | "backlog" | "ready") {
            anyhow::bail!("column must be off, backlog or ready");
        }
        std::fs::write(
            self.path.with_file_name("error-cards.json"),
            serde_json::to_string_pretty(s)?,
        )?;
        Ok(())
    }

    /// Every group, the most recently seen first.
    pub fn groups(&self) -> Vec<Group> {
        let _g = self.groups.lock().unwrap();
        let mut g = self.read();
        g.sort_by_key(|a| std::cmp::Reverse(a.last_at));
        g
    }

    /// Adds one occurrence; returns its group's id.
    pub fn record(&self, source: &str, message: &str, detail: &str, at: u64) -> Result<String> {
        let id = fingerprint(source, message, detail);
        let mut detail = detail.to_string();
        if detail.len() > MAX_DETAIL {
            let mut cut = MAX_DETAIL;
            while !detail.is_char_boundary(cut) {
                cut -= 1;
            }
            detail.truncate(cut);
            detail.push_str("\n…");
        }
        let _g = self.groups.lock().unwrap();
        let mut all = self.read();
        match all.iter_mut().find(|g| g.id == id) {
            Some(g) => {
                g.count += 1;
                g.last_at = at;
                g.message = message.to_string();
                g.detail = detail;
            }
            None => all.push(Group {
                id: id.clone(),
                source: source.to_string(),
                message: message.to_string(),
                detail,
                count: 1,
                first_at: at,
                last_at: at,
                card: None,
                filed_at: None,
                muted: false,
            }),
        }
        if all.len() > MAX_GROUPS {
            all.sort_by_key(|a| std::cmp::Reverse(a.last_at));
            all.truncate(MAX_GROUPS);
        }
        self.write(&all)?;
        Ok(id)
    }

    /// Changes one group; false when there is none with that id.
    pub fn update(&self, id: &str, f: impl FnOnce(&mut Group)) -> Result<bool> {
        let _g = self.groups.lock().unwrap();
        let mut all = self.read();
        let Some(g) = all.iter_mut().find(|g| g.id == id) else {
            return Ok(false);
        };
        f(g);
        self.write(&all)?;
        Ok(true)
    }

    /// Removes one group, or all of them with `None`.
    pub fn remove(&self, id: Option<&str>) -> Result<bool> {
        let _g = self.groups.lock().unwrap();
        let mut all = self.read();
        let before = all.len();
        match id {
            Some(id) => all.retain(|g| g.id != id),
            None => all.clear(),
        }
        self.write(&all)?;
        Ok(all.len() != before)
    }
}

/// Whether a group needs a (new) card. `card_open` says whether the card it
/// has is still on the board and not Done.
pub fn needs_card(g: &Group, card_open: bool) -> bool {
    if g.muted {
        return false;
    }
    match (&g.card, g.filed_at) {
        (None, _) => true,
        (Some(_), Some(at)) => !card_open && g.last_at > at,
        (Some(_), None) => !card_open,
    }
}

/// The card's title and body for a group.
pub fn card_text(g: &Group, again: bool) -> (String, String) {
    let mut title = format!("Fix: {}", g.message);
    if title.chars().count() > 90 {
        title = title.chars().take(89).collect::<String>() + "…";
    }
    let detail = if g.detail.is_empty() {
        String::new()
    } else {
        format!("\n\n```\n{}\n```", g.detail.replace("```", "'''"))
    };
    let body = format!(
        "harn logged this {} error {} time{}{}.\n\n**{}**{detail}\n\n\
         Find the root cause and fix it, with a test that fails before the fix. \
         Error group `{}` on the Logs page.",
        g.source,
        g.count,
        if g.count == 1 { "" } else { "s" },
        if again {
            ", again after its last card was done"
        } else {
            ""
        },
        g.message,
        g.id,
    );
    (title, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_occurrences_that_differ_in_numbers() {
        let a = fingerprint(
            "update",
            "npm exit status: 1",
            "src/Config.tsx(254,69): error TS1003: Identifier expected.",
        );
        let b = fingerprint(
            "update",
            "npm exit status: 1",
            "src/Config.tsx(260,12): error TS1003: Identifier expected.",
        );
        let c = fingerprint(
            "update",
            "npm exit status: 1",
            "src/api.ts(107,3): error TS2300: Duplicate identifier 'touches'.",
        );
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn records_counts_and_files_again_after_done() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        let id = log.record("worker", "boom 1", "", 10).unwrap();
        assert_eq!(log.record("worker", "boom 2", "", 20).unwrap(), id);
        let g = &log.groups()[0];
        assert_eq!((g.count, g.first_at, g.last_at), (2, 10, 20));
        assert!(needs_card(g, false));

        log.update(&id, |g| {
            g.card = Some("t1".into());
            g.filed_at = Some(25);
        })
        .unwrap();
        let g = &log.groups()[0];
        assert!(!needs_card(g, true));
        // Done, and not seen since: nothing to do.
        assert!(!needs_card(g, false));
        log.record("worker", "boom 3", "", 30).unwrap();
        let g = &log.groups()[0];
        assert!(!needs_card(g, true));
        assert!(needs_card(g, false));

        log.update(&id, |g| g.muted = true).unwrap();
        assert!(!needs_card(&log.groups()[0], false));
        assert!(log.remove(Some(&id)).unwrap());
        assert!(log.groups().is_empty());
    }

    #[test]
    fn splits_message_from_detail() {
        assert_eq!(split("a\nb\nc"), ("a", "b\nc"));
        assert_eq!(split(" one "), ("one", ""));
    }
}
