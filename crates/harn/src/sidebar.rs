//! How the web app's sidebar lists projects: which are pinned, which are
//! archived (hidden until asked for), and the order they were dragged into.
//! Kept in `~/.harn/sidebar.json`; only the web app reads it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    /// Project ids shown first, in this order.
    pub pinned: Vec<String>,
    /// Project ids hidden from the sidebar and the All board's picker.
    pub archived: Vec<String>,
    /// Project ids in the order they were dragged into; others follow by name.
    pub order: Vec<String>,
    /// Group ids whose section is collapsed.
    pub collapsed: Vec<String>,
}

fn path(home: &Path) -> PathBuf {
    home.join("sidebar.json")
}

pub fn load(home: &Path) -> Prefs {
    std::fs::read_to_string(path(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Saves `p` with ids that are not in `projects`/`groups` dropped, each list
/// without repeats, and nothing both pinned and archived (archive wins).
pub fn save(home: &Path, mut p: Prefs, projects: &[String], groups: &[String]) -> Result<Prefs> {
    fn clean(list: &mut Vec<String>, known: &[String]) {
        let mut seen = std::collections::HashSet::new();
        list.retain(|id| known.contains(id) && seen.insert(id.clone()));
    }
    clean(&mut p.pinned, projects);
    clean(&mut p.archived, projects);
    clean(&mut p.order, projects);
    clean(&mut p.collapsed, groups);
    let archived = p.archived.clone();
    p.pinned.retain(|id| !archived.contains(id));
    std::fs::create_dir_all(home)?;
    std::fs::write(path(home), serde_json::to_string_pretty(&p)?)?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_known_ids_once_and_archive_wins_over_pin() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Prefs::default());
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let saved = save(
            dir.path(),
            Prefs {
                pinned: ids(&["a", "b", "a", "gone"]),
                archived: ids(&["b"]),
                order: ids(&["c", "a", "c"]),
                collapsed: ids(&["g1", "nope"]),
            },
            &ids(&["a", "b", "c"]),
            &ids(&["g1"]),
        )
        .unwrap();
        assert_eq!(saved.pinned, ids(&["a"]));
        assert_eq!(saved.archived, ids(&["b"]));
        assert_eq!(saved.order, ids(&["c", "a"]));
        assert_eq!(saved.collapsed, ids(&["g1"]));
        assert_eq!(load(dir.path()), saved);
    }
}
