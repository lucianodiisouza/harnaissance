//! Picks a card's agent profile from the files its text names, so a profile
//! scoped to part of the repo (`paths = ["web/**"]`) is used automatically,
//! before falling back to the planner's or a person's explicit choice.

use std::path::Path;

use crate::config::Config;
use crate::context;

/// The name of the first profile (in `cfg.agents`' map order) whose `paths`
/// glob-match a file named in `task`, or `None` if nothing matches.
pub fn pick(cfg: &Config, repo_root: &Path, task: &str) -> Option<String> {
    let mentioned = context::mentioned_files(repo_root, task);
    if mentioned.is_empty() {
        return None;
    }
    cfg.agents.iter().find_map(|(name, profile)| {
        let matches = mentioned.iter().any(|f| {
            let f = f.to_string_lossy();
            profile.paths.iter().any(|pat| glob_match(pat, &f))
        });
        matches.then(|| name.clone())
    })
}

/// A small hand-rolled glob matcher: `*` matches anything but `/` within a
/// segment, `**` matches any number of segments (including none).
pub(crate) fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let p: Vec<&str> = path.split('/').collect();
    match_segments(&pat, &p)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    match pat.first() {
        None => path.is_empty(),
        Some(&"**") => {
            if pat.len() == 1 {
                return true;
            }
            (0..=path.len()).any(|i| match_segments(&pat[1..], &path[i..]))
        }
        Some(seg) => match path.first() {
            Some(p0) if match_segment(seg, p0) => match_segments(&pat[1..], &path[1..]),
            _ => false,
        },
    }
}

fn match_segment(pat: &str, seg: &str) -> bool {
    match pat.split_once('*') {
        None => pat == seg,
        Some((before, after)) => {
            seg.starts_with(before)
                && seg[before.len()..].ends_with(after)
                && seg.len() >= before.len() + after.len()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;

    fn cfg(agents: &[(&str, &[&str])]) -> Config {
        let mut c = Config::default();
        for (name, paths) in agents {
            c.agents.insert(
                (*name).into(),
                Profile {
                    paths: paths.iter().map(|s| s.to_string()).collect(),
                    ..Profile::default()
                },
            );
        }
        c
    }

    fn fixture() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("web/src")).unwrap();
        std::fs::write(d.path().join("web/src/App.tsx"), "x").unwrap();
        std::fs::create_dir_all(d.path().join("crates/harn/src")).unwrap();
        std::fs::write(d.path().join("crates/harn/src/lib.rs"), "x").unwrap();
        d
    }

    #[test]
    fn picks_the_profile_whose_paths_match_a_mentioned_file() {
        let d = fixture();
        let c = cfg(&[("web", &["web/**"])]);
        assert_eq!(
            pick(&c, d.path(), "fix web/src/App.tsx"),
            Some("web".into())
        );
    }

    #[test]
    fn no_mentioned_file_or_no_match_returns_none() {
        let d = fixture();
        let c = cfg(&[("web", &["web/**"])]);
        assert_eq!(pick(&c, d.path(), "fix the thing, no file named"), None);
        assert_eq!(pick(&c, d.path(), "fix crates/harn/src/lib.rs"), None);
    }

    #[test]
    fn ties_break_by_agents_map_order() {
        // BTreeMap iterates by key order, so "a" is tried before "web".
        let d = fixture();
        let c = cfg(&[("web", &["web/**"]), ("a", &["web/**"])]);
        assert_eq!(pick(&c, d.path(), "web/src/App.tsx"), Some("a".into()));
    }
}
