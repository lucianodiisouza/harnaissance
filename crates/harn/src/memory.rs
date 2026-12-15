//! Project memory: short lessons kept in `.harn/memory.md` under the project
//! root and handed to the agent with the context pack, so a mistake recorded
//! once is not repeated on the next run.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The memory file, relative to the project root.
pub const MEMORY_FILE: &str = ".harn/memory.md";

pub fn path(root: &Path) -> PathBuf {
    root.join(MEMORY_FILE)
}

/// Appends one lesson as a bullet. Blank lessons are ignored; line breaks
/// inside a lesson become spaces so each lesson stays one line.
pub fn add(root: &Path, lesson: &str) -> Result<()> {
    let lesson = lesson.split_whitespace().collect::<Vec<_>>().join(" ");
    if lesson.is_empty() {
        return Ok(());
    }
    let p = path(root);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .with_context(|| p.display().to_string())?;
    writeln!(f, "- {lesson}").with_context(|| p.display().to_string())
}

/// The memory file's text, or an empty string when there is none.
pub fn render(root: &Path) -> String {
    std::fs::read_to_string(path(root))
        .map(|t| t.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_appends_one_line_per_lesson_and_render_reads_them_back() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(render(d.path()), "");
        add(d.path(), "first\nlesson").unwrap();
        add(d.path(), "  ").unwrap();
        add(d.path(), "second").unwrap();
        assert_eq!(render(d.path()), "- first lesson\n- second");
    }
}
