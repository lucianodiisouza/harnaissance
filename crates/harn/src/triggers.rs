//! Cards that come from where the team already works: GitHub issues with a
//! chosen label (polled through `gh`) and Slack messages that mention the
//! bot (polled through the Slack Web API).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::board::{Column, Source, Task};
use crate::gh::{Comment, Issue};

const SLACK_TOKEN_FILE: &str = "slack-token";

/// Overridable so tests can point at a local fake server.
fn slack_base() -> String {
    std::env::var("HARN_SLACK_API_BASE").unwrap_or_else(|_| "https://slack.com/api".into())
}

fn slack_token_path(home: &Path) -> PathBuf {
    home.join(SLACK_TOKEN_FILE)
}

/// The Slack bot token stored in harn's home, if any.
pub fn slack_token(home: &Path) -> Option<String> {
    std::fs::read_to_string(slack_token_path(home))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn has_slack_token(home: &Path) -> bool {
    slack_token(home).is_some()
}

/// Stores the bot token in harn's home, readable by the owner only.
pub fn save_slack_token(home: &Path, token: &str) -> Result<()> {
    let token = token.trim();
    if token.is_empty() {
        bail!("the Slack token is empty");
    }
    std::fs::create_dir_all(home)?;
    crate::auth::write_private(&slack_token_path(home), &format!("{token}\n"))
}

/// One Slack Web API call; Slack answers 200 with `ok: false` on failure.
/// The error never contains the token.
fn slack_call(token: &str, method: &str, content_type: &str, body: String) -> Result<Value> {
    let url = format!("{}/{method}", slack_base().trim_end_matches('/'));
    let text = ureq::post(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .content_type(content_type)
        .send(body)
        .with_context(|| format!("calling Slack {method}"))?
        .body_mut()
        .read_to_string()
        .with_context(|| format!("reading Slack {method}"))?;
    let v: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing Slack {method}"))?;
    if v["ok"].as_bool() != Some(true) {
        bail!(
            "Slack {method} failed: {}",
            v["error"].as_str().unwrap_or("unknown error")
        );
    }
    Ok(v)
}

/// A call whose arguments Slack reads as form-urlencoded (the read methods
/// ignore a JSON body).
fn slack_form(token: &str, method: &str, args: &[(&str, &str)]) -> Result<Value> {
    let body = args
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                crate::github::urlencode(k),
                crate::github::urlencode(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    slack_call(token, method, "application/x-www-form-urlencoded", body)
}

/// A channel message, as far as the trigger cares.
#[derive(Debug, Clone, PartialEq)]
pub struct SlackMessage {
    pub ts: String,
    pub text: String,
    /// The thread's ts when the message is a reply in one.
    pub thread_ts: Option<String>,
    pub from_bot: bool,
}

/// The bot's own user id, to recognise its mention.
pub fn slack_bot_id(token: &str) -> Result<String> {
    let v = slack_form(token, "auth.test", &[])?;
    v["user_id"]
        .as_str()
        .map(str::to_string)
        .context("Slack auth.test returned no user_id")
}

/// The latest messages of a channel.
pub fn slack_history(token: &str, channel: &str) -> Result<Vec<SlackMessage>> {
    let v = slack_form(
        token,
        "conversations.history",
        &[("channel", channel), ("limit", "100")],
    )?;
    Ok(parse_history(&v))
}

fn parse_history(v: &Value) -> Vec<SlackMessage> {
    v["messages"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            Some(SlackMessage {
                ts: m["ts"].as_str()?.to_string(),
                text: m["text"].as_str().unwrap_or_default().to_string(),
                thread_ts: m["thread_ts"].as_str().map(str::to_string),
                from_bot: m.get("bot_id").is_some() || m["subtype"].as_str().is_some(),
            })
        })
        .collect()
}

/// Posts `text` in the thread started by the message `thread_ts`.
pub fn slack_post(token: &str, channel: &str, thread_ts: &str, text: &str) -> Result<()> {
    slack_call(
        token,
        "chat.postMessage",
        "application/json; charset=utf-8",
        json!({ "channel": channel, "thread_ts": thread_ts, "text": text }).to_string(),
    )
    .map(|_| ())
}

/// `channel:ts`, the external id of a card made from a Slack message.
pub fn slack_external_id(channel: &str, ts: &str) -> String {
    format!("{channel}:{ts}")
}

/// Top-level messages that mention the bot, not yet on the board (in any
/// column). Replies in a thread and messages from bots are not requests.
pub fn new_slack_messages(
    msgs: Vec<SlackMessage>,
    bot_id: &str,
    channel: &str,
    existing: &[Task],
) -> Vec<SlackMessage> {
    let mention = format!("<@{bot_id}>");
    let mut seen: std::collections::HashSet<String> = existing
        .iter()
        .filter(|t| t.source.kind == "slack")
        .filter_map(|t| t.source.external_id.clone())
        .collect();
    msgs.into_iter()
        .filter(|m| !m.from_bot && m.text.contains(&mention))
        .filter(|m| m.thread_ts.as_ref().is_none_or(|t| *t == m.ts))
        .filter(|m| seen.insert(slack_external_id(channel, &m.ts)))
        .collect()
}

/// Title, body and source for a card made from a Slack message.
pub fn slack_task_fields(
    channel: &str,
    bot_id: &str,
    m: &SlackMessage,
) -> (String, String, Source) {
    let text = m.text.replace(&format!("<@{bot_id}>"), "");
    let text = text.trim();
    let first = text.lines().next().unwrap_or_default().trim();
    let title: String = if first.is_empty() {
        "Slack request".into()
    } else {
        first.chars().take(80).collect()
    };
    (
        title,
        text.to_string(),
        Source {
            kind: "slack".into(),
            external_id: Some(slack_external_id(channel, &m.ts)),
            url: None,
        },
    )
}

/// `(channel, thread ts)` of a card made from Slack.
pub fn slack_thread(task: &Task) -> Option<(String, String)> {
    if task.source.kind != "slack" {
        return None;
    }
    let (channel, ts) = task.source.external_id.as_deref()?.split_once(':')?;
    Some((channel.to_string(), ts.to_string()))
}

fn column_name(c: Column) -> &'static str {
    match c {
        Column::Backlog => "backlog",
        Column::Ready => "ready",
        Column::Running => "running",
        Column::Review => "review",
        Column::Done => "done",
        Column::Failed => "failed",
    }
}

/// What to say in the thread now that the card sits in its column, if it is
/// a column worth a message and differs from the one last reported.
pub fn slack_status(task: &Task) -> Option<String> {
    let now = column_name(task.column);
    if task.slack_column.as_deref().unwrap_or("backlog") == now {
        return None;
    }
    let label = if task.number > 0 {
        format!("Card #{}", task.number)
    } else {
        "Card".to_string()
    };
    match task.column {
        Column::Running => Some(format!("{label} is running.")),
        Column::Review => Some(format!("{label} is ready for review.")),
        Column::Failed => Some(match task.error.as_deref().filter(|e| !e.is_empty()) {
            Some(e) => format!("{label} failed: {}", e.lines().next().unwrap_or(e)),
            None => format!("{label} failed."),
        }),
        Column::Done => {
            let mut text = format!("{label} is done: {}", task.title);
            if let Some(sha) = task.landed_sha.as_deref() {
                text.push_str(&format!(
                    "\nLanded as commit {}.",
                    &sha[..sha.len().min(10)]
                ));
            }
            if let Some(pr) = task.pr_url.as_deref().filter(|p| !p.is_empty()) {
                text.push_str(&format!("\nPull request: {pr}"));
            }
            Some(text)
        }
        _ => None,
    }
}

/// Records that the thread knows about the card's current column.
pub fn mark_slack_reported(task: &mut Task) {
    task.slack_column = Some(column_name(task.column).to_string());
}

/// `owner/repo#N`, read from the issue URL; `#N` when the URL is not a
/// GitHub issue link.
pub fn external_id(issue: &Issue) -> String {
    let repo = issue
        .url
        .split("://")
        .nth(1)
        .map(|rest| rest.split('/').collect::<Vec<_>>())
        .filter(|p| p.len() >= 3 && !p[1].is_empty() && !p[2].is_empty())
        .map(|p| format!("{}/{}", p[1], p[2]))
        .unwrap_or_default();
    format!("{repo}#{}", issue.number)
}

/// Title, body and source for a card made from an issue.
pub fn to_task_fields(issue: &Issue) -> (String, String, Source) {
    let link = format!("GitHub: {}", issue.url);
    let body = if issue.body.trim().is_empty() {
        link
    } else {
        format!("{}\n\n{link}", issue.body.trim())
    };
    (
        issue.title.trim().to_string(),
        body,
        Source {
            kind: "github".into(),
            external_id: Some(external_id(issue)),
            url: Some(issue.url.clone()),
        },
    )
}

/// The issues not yet on the board, in any column.
pub fn new_issues(issues: Vec<Issue>, existing: &[Task]) -> Vec<Issue> {
    let mut seen: std::collections::HashSet<String> = existing
        .iter()
        .filter(|t| t.source.kind == "github")
        .filter_map(|t| t.source.external_id.clone())
        .collect();
    issues
        .into_iter()
        .filter(|i| seen.insert(external_id(i)))
        .collect()
}

/// The request in a comment that starts with `@harn `, if it has one.
pub fn mention_request(body: &str) -> Option<String> {
    let rest = body.trim_start().strip_prefix("@harn")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let text = rest.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// `(comment id, request)` for each comment not handled yet that starts with
/// the mention. Bots (logins ending in `[bot]`, such as the one that opened
/// the PR for the card) are ignored.
pub fn new_requests(comments: &[Comment], handled: &[String]) -> Vec<(String, String)> {
    comments
        .iter()
        .filter(|c| !c.author.ends_with("[bot]") && !handled.contains(&c.id))
        .filter_map(|c| Some((c.id.clone(), mention_request(&c.body)?)))
        .collect()
}

/// What a failing CI does to a card that was sent back `rounds` times.
#[derive(Debug, PartialEq, Eq)]
pub enum CiStep {
    /// Send the card back to its agent.
    SendBack,
    /// The limit was just reached: say so once.
    LimitReached,
    /// Already said; leave the card alone.
    Quiet,
}

pub fn ci_step(rounds: u32, max: u32) -> CiStep {
    match rounds.cmp(&max) {
        std::cmp::Ordering::Less => CiStep::SendBack,
        std::cmp::Ordering::Equal => CiStep::LimitReached,
        std::cmp::Ordering::Greater => CiStep::Quiet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Column;

    fn comment(id: &str, author: &str, body: &str) -> Comment {
        Comment {
            id: id.into(),
            author: author.into(),
            body: body.into(),
        }
    }

    #[test]
    fn only_a_leading_mention_with_text_is_a_request() {
        assert_eq!(
            mention_request("  @harn  rename it\nplease "),
            Some("rename it\nplease".into())
        );
        assert_eq!(mention_request("@harn"), None);
        assert_eq!(mention_request("@harn   "), None);
        assert_eq!(mention_request("@harnaissance do"), None);
        assert_eq!(mention_request("please @harn do"), None);
    }

    #[test]
    fn handled_comments_bots_and_plain_comments_are_skipped() {
        let cs = vec![
            comment("1", "ann", "@harn one"),
            comment("2", "ann", "just a thought"),
            comment("3", "harn-app[bot]", "@harn three"),
            comment("4", "bob", "@harn four"),
        ];
        assert_eq!(
            new_requests(&cs, &["1".to_string()]),
            vec![("4".to_string(), "four".to_string())]
        );
        assert_eq!(new_requests(&cs, &[]).len(), 2);
    }

    #[test]
    fn ci_rounds_stop_at_the_limit_and_say_so_once() {
        assert_eq!(ci_step(0, 2), CiStep::SendBack);
        assert_eq!(ci_step(1, 2), CiStep::SendBack);
        assert_eq!(ci_step(2, 2), CiStep::LimitReached);
        assert_eq!(ci_step(3, 2), CiStep::Quiet);
        assert_eq!(ci_step(0, 0), CiStep::LimitReached);
    }

    fn issue(n: u64) -> Issue {
        Issue {
            number: n,
            title: format!(" Issue {n} "),
            body: "Do it".into(),
            url: format!("https://github.com/acme/widgets/issues/{n}"),
        }
    }

    fn card(i: &Issue, column: Column) -> Task {
        let (title, body, source) = to_task_fields(i);
        let mut t = Task::new("p", &title, &body, column, 1.0);
        t.source = source;
        t
    }

    #[test]
    fn external_id_names_the_repo() {
        assert_eq!(external_id(&issue(3)), "acme/widgets#3");
        let mut odd = issue(4);
        odd.url = String::new();
        assert_eq!(external_id(&odd), "#4");
    }

    #[test]
    fn maps_an_issue_to_card_fields() {
        let (title, body, source) = to_task_fields(&issue(1));
        assert_eq!(title, "Issue 1");
        assert!(body.starts_with("Do it"));
        assert!(body.contains("https://github.com/acme/widgets/issues/1"));
        assert_eq!(source.kind, "github");
        assert_eq!(source.external_id.as_deref(), Some("acme/widgets#1"));
        let mut bare = issue(2);
        bare.body.clear();
        assert!(to_task_fields(&bare).1.starts_with("GitHub: "));
    }

    #[test]
    fn polling_again_never_duplicates_whatever_column_the_card_is_in() {
        let existing = vec![card(&issue(1), Column::Done)];
        let fresh = new_issues(vec![issue(1), issue(2), issue(2)], &existing);
        assert_eq!(fresh, vec![issue(2)]);
        assert!(new_issues(vec![issue(1)], &existing).is_empty());
    }

    fn msg(ts: &str, text: &str) -> SlackMessage {
        SlackMessage {
            ts: ts.into(),
            text: text.into(),
            thread_ts: None,
            from_bot: false,
        }
    }

    fn slack_card(ts: &str, column: Column) -> Task {
        let mut t = Task::new("p", "t", "", column, 1.0);
        t.source = slack_task_fields("C1", "UBOT", &msg(ts, "<@UBOT> x")).2;
        t
    }

    #[test]
    fn only_top_level_human_mentions_become_cards_once() {
        let mut reply = msg("3.0", "<@UBOT> in a thread");
        reply.thread_ts = Some("1.0".into());
        let mut parent = msg("4.0", "<@UBOT> parent");
        parent.thread_ts = Some("4.0".into());
        let mut bot = msg("5.0", "<@UBOT> from a bot");
        bot.from_bot = true;
        let msgs = vec![
            msg("1.0", "<@UBOT> add a thing"),
            msg("2.0", "no mention"),
            reply,
            parent,
            bot,
            msg("6.0", "<@UBOT> again"),
            msg("6.0", "<@UBOT> again"),
        ];
        let existing = vec![slack_card("6.0", Column::Done)];
        let fresh = new_slack_messages(msgs, "UBOT", "C1", &existing);
        let ts: Vec<_> = fresh.iter().map(|m| m.ts.as_str()).collect();
        assert_eq!(ts, vec!["1.0", "4.0"]);
    }

    #[test]
    fn a_slack_message_maps_to_card_fields() {
        let (title, body, source) =
            slack_task_fields("C1", "UBOT", &msg("1.5", "<@UBOT> fix login\nit breaks"));
        assert_eq!(title, "fix login");
        assert_eq!(body, "fix login\nit breaks");
        assert_eq!(source.kind, "slack");
        assert_eq!(source.external_id.as_deref(), Some("C1:1.5"));
        assert_eq!(
            slack_task_fields("C1", "UBOT", &msg("1", "<@UBOT>")).0,
            "Slack request"
        );
        let mut t = slack_card("1.5", Column::Backlog);
        assert_eq!(slack_thread(&t), Some(("C1".into(), "1.5".into())));
        t.source.kind = "github".into();
        assert_eq!(slack_thread(&t), None);
    }

    #[test]
    fn each_column_change_is_reported_once() {
        let mut t = slack_card("1.5", Column::Ready);
        assert_eq!(slack_status(&t), None);
        t.column = Column::Running;
        assert!(slack_status(&t).unwrap().contains("running"));
        mark_slack_reported(&mut t);
        assert_eq!(slack_status(&t), None);
        t.column = Column::Done;
        t.landed_sha = Some("0123456789abcdef".into());
        t.pr_url = Some("https://github.com/o/r/pull/3".into());
        let done = slack_status(&t).unwrap();
        assert!(
            done.contains("0123456789") && done.contains("pull/3"),
            "{done}"
        );
        mark_slack_reported(&mut t);
        assert_eq!(slack_status(&t), None);
        t.column = Column::Failed;
        t.error = Some("boom\nmore".into());
        assert!(slack_status(&t).unwrap().ends_with("failed: boom"));
    }

    #[test]
    fn history_parsing_and_the_token_file() {
        let v = json!({"ok": true, "messages": [
            {"ts": "1.0", "text": "hi", "thread_ts": "1.0"},
            {"ts": "2.0", "text": "bot", "bot_id": "B1"},
            {"text": "no ts"}
        ]});
        let m = parse_history(&v);
        assert_eq!(m.len(), 2);
        assert!(!m[0].from_bot && m[1].from_bot);
        let d = tempfile::tempdir().unwrap();
        assert!(!has_slack_token(d.path()));
        assert!(save_slack_token(d.path(), " ").is_err());
        save_slack_token(d.path(), " xoxb-1 \n").unwrap();
        assert_eq!(slack_token(d.path()).as_deref(), Some("xoxb-1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(d.path().join(SLACK_TOKEN_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
