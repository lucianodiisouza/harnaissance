//! Keeps the machine awake while an agent is running, by holding a child
//! process the way `caffeinate -i` does on macOS. A no-op everywhere else:
//! `command` is empty, so [`Hold::update`] never spawns anything.

use std::process::{Child, Command, Stdio};

/// Starts and stops a held child process as the number of running cards
/// goes above and back down to zero.
pub struct Hold {
    /// The program to spawn; empty disables this (non-macOS).
    command: String,
    args: Vec<String>,
    child: Option<Child>,
}

impl Default for Hold {
    #[cfg(target_os = "macos")]
    fn default() -> Self {
        Self::new("caffeinate", &["-i"])
    }

    #[cfg(not(target_os = "macos"))]
    fn default() -> Self {
        Self::new("", &[])
    }
}

impl Hold {
    pub fn new(command: &str, args: &[&str]) -> Self {
        Self {
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            child: None,
        }
    }

    /// Call after each tick with how many cards are running now: starts the
    /// hold on the 0 -> non-zero edge, reuses it while it stays non-zero,
    /// and releases it on the way back to 0.
    pub fn update(&mut self, running: usize) {
        if self.command.is_empty() {
            return;
        }
        if running > 0 {
            if self.child.is_none() {
                match Command::new(&self.command)
                    .args(&self.args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(c) => self.child = Some(c),
                    Err(e) => eprintln!("harn serve: power: failed to start {}: {e}", self.command),
                }
            }
        } else if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    #[cfg(test)]
    fn holding(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.update(0);
    }
}

// The fake `caffeinate` is a `#!/bin/sh` script.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_sleeper() -> (tempfile::TempDir, String) {
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("hold");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = script.display().to_string();
        (d, path)
    }

    #[test]
    fn starts_once_and_stops_when_idle() {
        let (_d, script) = fake_sleeper();
        let mut hold = Hold::new(&script, &[]);

        hold.update(1);
        assert!(hold.holding(), "first card should start the hold");
        let pid = hold.child.as_ref().unwrap().id();

        hold.update(2);
        assert_eq!(
            hold.child.as_ref().unwrap().id(),
            pid,
            "a second running card reuses the hold instead of restarting it"
        );

        hold.update(0);
        assert!(!hold.holding(), "back to idle releases the hold");
    }

    #[test]
    fn disabled_when_the_command_is_empty() {
        let mut hold = Hold::new("", &[]);
        hold.update(1);
        assert!(!hold.holding());
    }
}
