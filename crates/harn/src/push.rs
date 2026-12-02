//! Sends a push notification to every browser subscribed in
//! `<home>/push_subscriptions.json`. Subscribing happens elsewhere; this
//! module only delivers.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub endpoint: String,
}

fn subscriptions_path(home: &Path) -> PathBuf {
    home.join("push_subscriptions.json")
}

pub fn subscriptions(home: &Path) -> Result<Vec<Subscription>> {
    match std::fs::read_to_string(subscriptions_path(home)) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Sends `title`/`body` to every stored subscription. A dead subscription's
/// delivery failure is logged, not returned, so it does not stop the rest.
pub fn notify(home: &Path, title: &str, body: &str) -> Result<()> {
    for sub in subscriptions(home)? {
        let out = Command::new("curl")
            .args(["-s", "-o", "/dev/null", "-X", "POST"])
            .arg(&sub.endpoint)
            .args(["-H", "Content-Type: application/json"])
            .arg("-d")
            .arg(serde_json::json!({ "title": title, "body": body }).to_string())
            .output();
        if let Err(e) = out {
            eprintln!("harn: push to {}: {e:#}", sub.endpoint);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_subscriptions_file_means_no_subscriptions() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(subscriptions(home.path()).unwrap(), Vec::new());
        notify(home.path(), "t", "b").unwrap();
    }

    #[test]
    fn reads_stored_subscriptions() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            subscriptions_path(home.path()),
            r#"[{"endpoint": "https://example.com/push/1"}]"#,
        )
        .unwrap();
        let subs = subscriptions(home.path()).unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].endpoint, "https://example.com/push/1");
    }
}
