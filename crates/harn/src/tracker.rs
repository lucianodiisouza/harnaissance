//! Cards from an existing tracker. Linear is the first one: a single GraphQL
//! endpoint, one API key sent as the `Authorization` header, and simple
//! `commentCreate` and `issueUpdate` mutations. (Jira needs a per-site URL,
//! email plus token and workflow transitions; Monday needs board and column
//! ids.)
//!
//! The key lives outside the repo: `HARN_LINEAR_API_KEY`, else
//! `<home>/linear_api_key` (0600). It is never returned to HTTP callers.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::board::{Source, Task};
use crate::config::Tracker;

const KEY_ENV: &str = "HARN_LINEAR_API_KEY";
const KEY_FILE: &str = "linear_api_key";

/// An issue as the tracker reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    /// The tracker's own id, kept as the card's `externalId`.
    pub id: String,
    /// The human key, such as `ENG-12`.
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub url: String,
}

/// What the server needs from a tracker; a trait so tests can fake it.
pub trait Client: Send + Sync {
    /// Open issues for the configured team (and project and label, if set).
    fn list_issues(&self, cfg: &Tracker) -> Result<Vec<Issue>>;
    /// Comment on an issue.
    fn comment(&self, issue_id: &str, body: &str) -> Result<()>;
    /// Move an issue to the done state (`cfg.done_state`, else the team's
    /// first completed state).
    fn set_done(&self, cfg: &Tracker, issue_id: &str) -> Result<()>;
}

fn api_base() -> String {
    std::env::var("HARN_LINEAR_API_BASE").unwrap_or_else(|_| "https://api.linear.app".into())
}

/// The API key: the env var, else the trimmed key file in harn's home.
pub fn api_key(home: &Path) -> Option<String> {
    if let Ok(v) = std::env::var(KEY_ENV) {
        let v = v.trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    std::fs::read_to_string(home.join(KEY_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn has_api_key(home: &Path) -> bool {
    api_key(home).is_some()
}

/// Stores the key in harn's home, readable by the owner only.
pub fn save_api_key(home: &Path, key: &str) -> Result<()> {
    let key = key.trim();
    if key.is_empty() {
        bail!("the Linear API key is empty");
    }
    std::fs::create_dir_all(home)?;
    let path = home.join(KEY_FILE);
    std::fs::write(&path, format!("{key}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Title, body and source for a card made from an issue.
pub fn to_task_fields(issue: &Issue) -> (String, String, Source) {
    let link = format!("Linear: {} ({})", issue.identifier, issue.url);
    let body = if issue.description.trim().is_empty() {
        link
    } else {
        format!("{}\n\n{link}", issue.description.trim())
    };
    (
        issue.title.trim().to_string(),
        body,
        Source {
            kind: "linear".into(),
            external_id: Some(issue.id.clone()),
            url: Some(issue.url.clone()),
        },
    )
}

/// The issues not yet on the board, in any column.
pub fn new_issues(issues: Vec<Issue>, existing: &[Task]) -> Vec<Issue> {
    let mut seen: std::collections::HashSet<String> = existing
        .iter()
        .filter(|t| t.source.kind == "linear")
        .filter_map(|t| t.source.external_id.clone())
        .collect();
    issues
        .into_iter()
        .filter(|i| seen.insert(i.id.clone()))
        .collect()
}

/// The comment left on the issue when its card lands.
pub fn landing_comment(task: &Task, sha: &str, pr_url: Option<&str>) -> String {
    let short = &sha[..sha.len().min(10)];
    let mut text = format!("harn landed this as commit {short}");
    if task.number > 0 {
        text.push_str(&format!(" (card #{})", task.number));
    }
    text.push('.');
    if let Some(pr) = pr_url.filter(|p| !p.is_empty()) {
        text.push_str(&format!("\nPull request: {pr}"));
    }
    text
}

/// Parses the `issues` query answer.
pub fn parse_issues(reply: &Value) -> Result<Vec<Issue>> {
    check_errors(reply)?;
    let nodes = reply["data"]["issues"]["nodes"]
        .as_array()
        .ok_or_else(|| anyhow!("Linear answered without data.issues.nodes"))?;
    let s = |n: &Value, k: &str| n[k].as_str().unwrap_or("").to_string();
    Ok(nodes
        .iter()
        .filter(|n| n["id"].as_str().is_some())
        .map(|n| Issue {
            id: s(n, "id"),
            identifier: s(n, "identifier"),
            title: s(n, "title"),
            description: s(n, "description"),
            url: s(n, "url"),
        })
        .collect())
}

fn check_errors(reply: &Value) -> Result<()> {
    if let Some(errs) = reply["errors"].as_array().filter(|e| !e.is_empty()) {
        let msg = errs
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect::<Vec<_>>()
            .join("; ");
        bail!("Linear: {msg}");
    }
    Ok(())
}

/// The real Linear, over GraphQL.
pub struct Linear {
    key: String,
}

impl Linear {
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }

    /// A client from the stored key, or `None` without one.
    pub fn from_home(home: &Path) -> Option<Self> {
        api_key(home).map(Self::new)
    }

    fn graphql(&self, query: &str, variables: Value) -> Result<Value> {
        let url = format!("{}/graphql", api_base().trim_end_matches('/'));
        let body = json!({ "query": query, "variables": variables }).to_string();
        let text = ureq::post(&url)
            .header("Authorization", &self.key)
            .header("Content-Type", "application/json")
            .send(body.as_str())
            .context("calling Linear")?
            .body_mut()
            .read_to_string()
            .context("reading Linear's answer")?;
        let reply: Value = serde_json::from_str(&text).context("parsing Linear's answer")?;
        check_errors(&reply)?;
        Ok(reply)
    }
}

const ISSUES_QUERY: &str = "query($filter: IssueFilter) { issues(filter: $filter, first: 100) \
{ nodes { id identifier title description url } } }";

const STATES_QUERY: &str = "query($filter: WorkflowStateFilter) { workflowStates(filter: $filter) \
{ nodes { id name type } } }";

impl Client for Linear {
    fn list_issues(&self, cfg: &Tracker) -> Result<Vec<Issue>> {
        let mut filter = json!({
            "team": { "key": { "eq": cfg.team } },
            "state": { "type": { "nin": ["completed", "canceled"] } },
        });
        if let Some(p) = &cfg.project {
            filter["project"] = json!({ "name": { "eq": p } });
        }
        if let Some(l) = &cfg.label {
            filter["labels"] = json!({ "some": { "name": { "eq": l } } });
        }
        parse_issues(&self.graphql(ISSUES_QUERY, json!({ "filter": filter }))?)
    }

    fn comment(&self, issue_id: &str, body: &str) -> Result<()> {
        self.graphql(
            "mutation($id: String!, $body: String!) \
             { commentCreate(input: { issueId: $id, body: $body }) { success } }",
            json!({ "id": issue_id, "body": body }),
        )?;
        Ok(())
    }

    fn set_done(&self, cfg: &Tracker, issue_id: &str) -> Result<()> {
        let mut filter = json!({ "team": { "key": { "eq": cfg.team } } });
        match &cfg.done_state {
            Some(name) => filter["name"] = json!({ "eq": name }),
            None => filter["type"] = json!({ "eq": "completed" }),
        }
        let reply = self.graphql(STATES_QUERY, json!({ "filter": filter }))?;
        let state = reply["data"]["workflowStates"]["nodes"]
            .as_array()
            .and_then(|n| n.first())
            .and_then(|n| n["id"].as_str())
            .ok_or_else(|| anyhow!("Linear has no matching done state for team {}", cfg.team))?;
        self.graphql(
            "mutation($id: String!, $state: String!) \
             { issueUpdate(id: $id, input: { stateId: $state }) { success } }",
            json!({ "id": issue_id, "state": state }),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Column;
    use crate::config::Config;
    use std::sync::Mutex;

    // Env vars are process-wide; tests touching HARN_LINEAR_API_KEY take this.
    static ENV: Mutex<()> = Mutex::new(());

    fn issue(id: &str) -> Issue {
        Issue {
            id: id.into(),
            identifier: format!("ENG-{id}"),
            title: format!("Issue {id}"),
            description: "Do the thing".into(),
            url: format!("https://linear.app/x/issue/ENG-{id}"),
        }
    }

    fn task_from(issue: &Issue) -> Task {
        let (title, body, source) = to_task_fields(issue);
        let mut t = Task::new("p", &title, &body, Column::Backlog, 1.0);
        t.source = source;
        t
    }

    #[test]
    fn parses_a_linear_response() {
        let reply = json!({"data": {"issues": {"nodes": [
            {"id": "a1", "identifier": "ENG-1", "title": "Fix it",
             "description": null, "url": "https://linear.app/x/ENG-1"},
            {"id": "a2", "identifier": "ENG-2", "title": "Add it",
             "description": "More", "url": "https://linear.app/x/ENG-2"}
        ]}}});
        let issues = parse_issues(&reply).unwrap();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].description, "");
        assert_eq!(issues[1].identifier, "ENG-2");
        let err = parse_issues(&json!({"errors": [{"message": "bad key"}]})).unwrap_err();
        assert!(err.to_string().contains("bad key"));
    }

    #[test]
    fn maps_an_issue_to_card_fields() {
        let (title, body, source) = to_task_fields(&issue("1"));
        assert_eq!(title, "Issue 1");
        assert!(body.starts_with("Do the thing"));
        assert!(body.contains("https://linear.app/x/issue/ENG-1"));
        assert_eq!(source.kind, "linear");
        assert_eq!(source.external_id.as_deref(), Some("1"));
        let mut bare = issue("2");
        bare.description.clear();
        assert!(to_task_fields(&bare).1.starts_with("Linear: ENG-2"));
    }

    #[test]
    fn reimporting_never_duplicates() {
        let existing = vec![task_from(&issue("1"))];
        let fresh = new_issues(vec![issue("1"), issue("2"), issue("2")], &existing);
        assert_eq!(fresh, vec![issue("2")]);
        assert!(new_issues(vec![issue("1")], &existing).is_empty());
    }

    #[test]
    fn config_parses_validates_and_defaults_to_absent() {
        assert!(Config::parse("").unwrap().tracker.is_none());
        let c = Config::parse(
            "[tracker]\nkind = \"linear\"\nteam = \"ENG\"\nproject = \"App\"\n\
             label = \"harn\"\ndone = true\ndone_state = \"Shipped\"",
        )
        .unwrap();
        let t = c.tracker.unwrap();
        assert_eq!(t.team, "ENG");
        assert_eq!(t.project.as_deref(), Some("App"));
        assert_eq!(t.label.as_deref(), Some("harn"));
        assert!(t.done);
        assert_eq!(t.done_state.as_deref(), Some("Shipped"));
        let t = Config::parse("[tracker]\nkind = \"linear\"\nteam = \"ENG\"")
            .unwrap()
            .tracker
            .unwrap();
        assert!(!t.done);
        let err = Config::parse("[tracker]\nkind = \"jira\"\nteam = \"X\"").unwrap_err();
        assert!(format!("{err:#}").contains("jira"));
        assert!(Config::parse("[tracker]\nkind = \"linear\"").is_err());
    }

    #[test]
    fn key_comes_from_env_then_file_and_is_saved_private() {
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::remove_var(KEY_ENV);
        assert!(!has_api_key(dir.path()));
        save_api_key(dir.path(), "  lin_file \n").unwrap();
        assert_eq!(api_key(dir.path()).as_deref(), Some("lin_file"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::env::set_var(KEY_ENV, "lin_env");
        assert_eq!(api_key(dir.path()).as_deref(), Some("lin_env"));
        std::env::remove_var(KEY_ENV);
        assert!(save_api_key(dir.path(), "  ").is_err());
    }

    #[test]
    fn landing_comment_with_and_without_a_pr() {
        let mut t = Task::new("p", "t", "", Column::Done, 1.0);
        t.number = 7;
        let plain = landing_comment(&t, "0123456789abcdef", None);
        assert!(plain.contains("0123456789"));
        assert!(plain.contains("#7"));
        assert!(!plain.contains("Pull request"));
        let pr = landing_comment(&t, "abc", Some("https://github.com/o/r/pull/3"));
        assert!(pr.contains("abc"));
        assert!(pr.contains("Pull request: https://github.com/o/r/pull/3"));
    }

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
    }

    impl Client for Fake {
        fn list_issues(&self, _: &Tracker) -> Result<Vec<Issue>> {
            Ok(vec![issue("1"), issue("2")])
        }
        fn comment(&self, id: &str, body: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("comment {id} {body}"));
            Ok(())
        }
        fn set_done(&self, _: &Tracker, id: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("done {id}"));
            Ok(())
        }
    }

    #[test]
    fn a_fake_client_drives_import_and_report() {
        let cfg = Config::parse("[tracker]\nkind = \"linear\"\nteam = \"ENG\"\ndone = true")
            .unwrap()
            .tracker
            .unwrap();
        let fake = Fake::default();
        let fresh = new_issues(fake.list_issues(&cfg).unwrap(), &[task_from(&issue("1"))]);
        assert_eq!(fresh.len(), 1);
        fake.comment(&fresh[0].id, "landed").unwrap();
        fake.set_done(&cfg, &fresh[0].id).unwrap();
        assert_eq!(
            *fake.calls.lock().unwrap(),
            vec!["comment 2 landed".to_string(), "done 2".to_string()]
        );
    }
}
