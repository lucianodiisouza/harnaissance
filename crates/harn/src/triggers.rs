//! Cards that come from where the team already works. For now: GitHub
//! issues with a chosen label, polled through `gh`.

use crate::board::{Source, Task};
use crate::gh::Issue;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Column;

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
