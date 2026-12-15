//! Starting a project from an empty folder: the starter files and the
//! first card. The git and registry steps live in `git` and `serve`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::git;

/// Refuses a target that is inside another git repository, judged from its
/// nearest existing ancestor, before anything is created.
pub fn check_target(target: &Path) -> Result<()> {
    let mut near = target;
    while !near.exists() {
        match near.parent() {
            Some(p) => near = p,
            None => break,
        }
    }
    if let Ok(root) = git::repo_root(near) {
        bail!(
            "{} is inside the git repository {}; pick a folder outside it",
            target.display(),
            root.display()
        );
    }
    Ok(())
}

/// Writes `README.md` and, when a description was given, `AGENTS.md`, each
/// only if it does not exist. Returns the files written.
pub fn write_starter_files(dir: &Path, name: &str, description: &str) -> Result<Vec<PathBuf>> {
    let description = description.trim();
    let mut wrote = Vec::new();
    let readme = dir.join("README.md");
    if !readme.exists() {
        let mut text = format!("# {name}\n");
        if !description.is_empty() {
            text.push_str(&format!("\n{description}\n"));
        }
        std::fs::write(&readme, text)?;
        wrote.push(readme);
    }
    let agents = dir.join("AGENTS.md");
    if !description.is_empty() && !agents.exists() {
        let text = format!(
            "# {name}: rules for agents\n\n## About\n\n{description}\n\n\
             ## Rules\n\n- Keep the build, lint and test commands green; they are the `checks` in harn.toml.\n\
             - Add a test next to the code you change.\n\
             - Do not commit: harn commits after the checks pass.\n"
        );
        std::fs::write(&agents, text)?;
        wrote.push(agents);
    }
    Ok(wrote)
}

/// The spec of the "Set up the project" card.
pub fn first_card_spec(name: &str, description: &str, kind: Option<&str>) -> String {
    let stack = match kind.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => format!(" The project kind is: {k}."),
        None => String::new(),
    };
    format!(
        "## Goal\nSet up {name} as a working project skeleton: {}{stack}\n\n\
         ## Context\n- The folder holds only a README.md and an AGENTS.md written from the description above.\n\
         - harn.toml has no `checks` yet, so a card passes as soon as the agent stops.\n\n\
         ## Acceptance criteria\n\
         - [ ] A working skeleton in the described stack, with build, lint and test commands that pass.\n\
         - [ ] AGENTS.md holds the project's rules: layout, conventions, and how to build, lint and test.\n\
         - [ ] Those commands are written as `checks` (and formatters as `fixes`) in harn.toml.\n\n\
         ## Out of scope\n- Features beyond the skeleton and one passing example test.",
        description.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_target_inside_another_repository() {
        let repo = git::tests::temp_repo();
        let target = repo.path().join("new").join("deeper");
        let e = check_target(&target).unwrap_err().to_string();
        assert!(e.contains("inside the git repository"), "{e}");
        assert!(!repo.path().join("new").exists());
        let free = tempfile::tempdir().unwrap();
        check_target(&free.path().join("x")).unwrap();
    }

    #[test]
    fn existing_files_are_left_untouched() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("README.md"), "mine\n").unwrap();
        std::fs::write(d.path().join("AGENTS.md"), "my rules\n").unwrap();
        std::fs::write(d.path().join("keep.txt"), "keep\n").unwrap();
        let wrote = write_starter_files(d.path(), "App", "an app").unwrap();
        assert!(wrote.is_empty());
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
        assert_eq!(read("README.md"), "mine\n");
        assert_eq!(read("AGENTS.md"), "my rules\n");
        assert_eq!(read("keep.txt"), "keep\n");
    }

    #[test]
    fn agents_md_only_with_a_description() {
        let d = tempfile::tempdir().unwrap();
        write_starter_files(d.path(), "App", "").unwrap();
        assert!(d.path().join("README.md").exists());
        assert!(!d.path().join("AGENTS.md").exists());
        write_starter_files(d.path(), "App", "a todo api").unwrap();
        assert!(std::fs::read_to_string(d.path().join("AGENTS.md"))
            .unwrap()
            .contains("a todo api"));
    }

    #[test]
    fn the_first_card_spec_has_the_sections() {
        let s = first_card_spec("App", "a todo api in Rust", Some("api"));
        for h in [
            "## Goal",
            "## Context",
            "## Acceptance criteria",
            "## Out of scope",
        ] {
            assert!(s.contains(h), "{h}");
        }
        assert!(s.contains("a todo api in Rust"));
        assert!(s.contains("AGENTS.md"));
        assert!(s.contains("`checks`"));
    }
}
