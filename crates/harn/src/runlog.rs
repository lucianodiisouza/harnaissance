//! One JSONL file per run under `.harn/runs/`. Each line is an event; together
//! they become the first evaluation suite.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{json, Value};

pub struct RunLog {
    pub path: PathBuf,
    file: File,
}

pub fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

impl RunLog {
    /// Creates `<root>/.harn/runs/<unix-ms>-<slug>.jsonl`.
    pub fn create(root: &Path, slug: &str) -> Result<Self> {
        let dir = root.join(crate::git::HARN_DIR).join("runs");
        Self::open(&dir, &format!("{}-{slug}.jsonl", now_ms()))
    }

    /// Creates `<root>/.harn/evals/<unix-ms>.jsonl`.
    pub fn create_eval(root: &Path) -> Result<Self> {
        let dir = root.join(crate::git::HARN_DIR).join("evals");
        Self::open(&dir, &format!("{}.jsonl", now_ms()))
    }

    /// Opens an existing log to add events at its end.
    pub fn append(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .append(true)
            .open(path)
            .with_context(|| path.display().to_string())?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    fn open(dir: &Path, file_name: &str) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        let path = dir.join(file_name);
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .with_context(|| path.display().to_string())?;
        Ok(Self { path, file })
    }

    /// Appends `{"event": <name>, "ts_ms": <now>, ...fields}`.
    pub fn event<T: Serialize>(&mut self, name: &str, fields: &T) -> Result<()> {
        let mut obj = json!({ "event": name, "ts_ms": now_ms() as u64 });
        if let Value::Object(extra) = serde_json::to_value(fields)? {
            obj.as_object_mut().unwrap().extend(extra);
        }
        writeln!(self.file, "{obj}")?;
        self.file.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_json_object_per_line() {
        let d = tempfile::tempdir().unwrap();
        let mut log = RunLog::create(d.path(), "t").unwrap();
        log.event("run_start", &json!({ "task": "x" })).unwrap();
        log.event("run_end", &json!({ "status": "passed" }))
            .unwrap();
        assert!(log.path.starts_with(d.path().join(".harn/runs")));
        let text = std::fs::read_to_string(&log.path).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["event"], "run_start");
        assert_eq!(lines[0]["task"], "x");
        assert_eq!(lines[1]["status"], "passed");
        assert!(lines[1]["ts_ms"].as_u64().unwrap() > 0);
    }
}
