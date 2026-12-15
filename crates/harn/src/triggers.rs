//! Cards that come from where the team already works. For now: GitHub
//! issues with a chosen label, polled through `gh`.

use crate::board::{Source, Task};
use crate::gh::{Comment, Issue};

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
}
