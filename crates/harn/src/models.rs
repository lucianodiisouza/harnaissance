//! Picks the model for a role and a card from the `[models]` tiers, and says
//! why. A profile's own `model`, or an agent a person chose for the card,
//! always wins over a tier.

use crate::board::Task;
use crate::config::Config;

/// What the agent is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Planner,
    Implementer,
    Reviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Light,
    Standard,
    Heavy,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Light => "light",
            Tier::Standard => "standard",
            Tier::Heavy => "heavy",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// `None` when a profile or a person fixed the model, or `[models]` is empty.
    pub tier: Option<Tier>,
    /// The model to run, `None` to keep `[agent] model`.
    pub model: Option<String>,
    pub reason: String,
}

pub(crate) const LONG_BODY: usize = 4000;

/// The model for `role` on `task`, on the 1-based `attempt` of this run.
/// `cfg` is the config the agent runs with (the role's, for the reviewer).
pub fn choose(cfg: &Config, role: Role, task: &Task, attempt: u32) -> Choice {
    if task.agent.is_some() && role == Role::Implementer {
        return fixed(cfg, "agent chosen for the card");
    }
    if let Some(r) = &cfg.role {
        if cfg.profile(&r.name).is_some_and(|p| p.model.is_some()) {
            return fixed(cfg, &format!("profile {} sets its model", r.name));
        }
    }
    let m = &cfg.models;
    if m.light.is_none() && m.standard.is_none() && m.heavy.is_none() {
        return Choice {
            tier: None,
            model: None,
            reason: "no [models] tiers".into(),
        };
    }
    let (tier, why) = match role {
        Role::Planner => (Tier::Light, "planner".to_string()),
        Role::Reviewer => (Tier::Standard, "reviewer".to_string()),
        Role::Implementer => implementer_tier(task, attempt),
    };
    let model = match tier {
        Tier::Light => m
            .light
            .as_ref()
            .or(m.standard.as_ref())
            .or(m.heavy.as_ref()),
        Tier::Standard => m.standard.as_ref().or(m.heavy.as_ref()),
        Tier::Heavy => m.heavy.as_ref(),
    }
    .cloned();
    Choice {
        tier: Some(tier),
        model,
        reason: format!("{}: {why}", tier.as_str()),
    }
}

fn fixed(cfg: &Config, why: &str) -> Choice {
    Choice {
        tier: None,
        model: cfg.agent.model.clone(),
        reason: why.to_string(),
    }
}

fn implementer_tier(task: &Task, attempt: u32) -> (Tier, String) {
    if attempt >= 2 {
        return (Tier::Heavy, format!("attempt {attempt} failed checks"));
    }
    if task.attempts >= 1 {
        return (
            Tier::Heavy,
            format!("the card already ran {} time(s)", task.attempts),
        );
    }
    if docs_only(task) {
        return (Tier::Light, "docs-only card".into());
    }
    if task.body.chars().count() > LONG_BODY {
        return (Tier::Heavy, "long card".into());
    }
    if checklist_folders(&task.body) >= 3 {
        return (Tier::Heavy, "checklist spans 3+ top-level folders".into());
    }
    (Tier::Standard, "implementer".into())
}

/// A path-like word: has a `/`, or a short alphabetic extension.
pub(crate) fn path_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|w| {
            let w = w.trim_matches(|c: char| "`'\"()[]{}<>,;:!?*".contains(c));
            let w = w.trim_end_matches('.');
            let w = w.strip_prefix("./").unwrap_or(w);
            if w.is_empty() || w.contains("://") {
                return None;
            }
            let ext = w.rsplit_once('.').map(|(_, e)| e);
            let has_ext = ext.is_some_and(|e| {
                (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphabetic())
            });
            (w.contains('/') || has_ext).then(|| w.to_string())
        })
        .collect()
}

fn docs_only(task: &Task) -> bool {
    docs_text(&task.title, &task.body)
}

/// A docs-only card, from its title and body.
pub(crate) fn docs_text(title: &str, body: &str) -> bool {
    if title.trim().to_lowercase().starts_with("doc") {
        return true;
    }
    let files = path_words(&format!("{title}\n{body}"));
    !files.is_empty()
        && files
            .iter()
            .all(|f| f.ends_with(".md") || f.starts_with("docs/"))
}

/// How many distinct top-level folders the checklist items name.
pub(crate) fn checklist_folders(body: &str) -> usize {
    let mut folders: Vec<String> = Vec::new();
    for line in body.lines() {
        let l = line.trim_start();
        let item = ["- [ ]", "- [x]", "- [X]", "* [ ]", "* [x]", "* [X]"]
            .iter()
            .find_map(|p| l.strip_prefix(p));
        let Some(item) = item else { continue };
        for w in path_words(item) {
            if let Some((top, _)) = w.split_once('/') {
                if !top.is_empty() && !folders.iter().any(|f| f == top) {
                    folders.push(top.to_string());
                }
            }
        }
    }
    folders.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Column;
    use crate::config::Profile;

    fn cfg() -> Config {
        let mut c = Config::default();
        c.models.light = Some("haiku".into());
        c.models.standard = Some("sonnet".into());
        c.models.heavy = Some("opus".into());
        c
    }

    fn card(title: &str, body: &str) -> Task {
        Task::new("p", title, body, Column::Ready, 1.0)
    }

    fn pick(c: &Config, role: Role, t: &Task, attempt: u32) -> (Option<String>, String) {
        let ch = choose(c, role, t, attempt);
        (ch.model, ch.reason)
    }

    #[test]
    fn planner_is_light_and_reviewer_standard() {
        let t = card("Add a thing", "");
        assert_eq!(
            pick(&cfg(), Role::Planner, &t, 1).0.as_deref(),
            Some("haiku")
        );
        assert_eq!(
            pick(&cfg(), Role::Reviewer, &t, 2).0.as_deref(),
            Some("sonnet")
        );
    }

    #[test]
    fn docs_only_cards_are_light() {
        let (m, r) = pick(
            &cfg(),
            Role::Implementer,
            &card("Fix", "Update README.md and docs/guide.md"),
            1,
        );
        assert_eq!(
            (m.as_deref(), r.as_str()),
            (Some("haiku"), "light: docs-only card")
        );
        let (m, _) = pick(&cfg(), Role::Implementer, &card("Docs: explain x", ""), 1);
        assert_eq!(m.as_deref(), Some("haiku"));
        let (m, _) = pick(
            &cfg(),
            Role::Implementer,
            &card("Fix", "Edit README.md and src/a.rs"),
            1,
        );
        assert_eq!(m.as_deref(), Some("sonnet"));
    }

    #[test]
    fn plain_implementer_is_standard() {
        let (m, r) = pick(
            &cfg(),
            Role::Implementer,
            &card("Add a flag", "in src/main.rs"),
            1,
        );
        assert_eq!(
            (m.as_deref(), r.as_str()),
            (Some("sonnet"), "standard: implementer")
        );
    }

    #[test]
    fn long_or_wide_cards_are_heavy() {
        let long = card("Big", &"x".repeat(4001));
        assert_eq!(
            pick(&cfg(), Role::Implementer, &long, 1).0.as_deref(),
            Some("opus")
        );
        let wide = card(
            "Wide",
            "- [ ] change src/a.rs\n- [x] change web/b.ts\n- [ ] change docs/c.md",
        );
        assert_eq!(
            pick(&cfg(), Role::Implementer, &wide, 1).0.as_deref(),
            Some("opus")
        );
        let narrow = card("Narrow", "- [ ] src/a.rs\n- [ ] src/b.rs\n- [ ] web/c.ts");
        assert_eq!(
            pick(&cfg(), Role::Implementer, &narrow, 1).0.as_deref(),
            Some("sonnet")
        );
    }

    #[test]
    fn a_failed_attempt_escalates() {
        let t = card("Add a flag", "");
        let (m, r) = pick(&cfg(), Role::Implementer, &t, 2);
        assert_eq!(
            (m.as_deref(), r.as_str()),
            (Some("opus"), "heavy: attempt 2 failed checks")
        );
        let mut again = card("Docs: x", "");
        again.attempts = 1;
        assert_eq!(
            pick(&cfg(), Role::Implementer, &again, 1).0.as_deref(),
            Some("opus")
        );
    }

    #[test]
    fn missing_tiers_fall_back_up_then_to_the_agent_model() {
        let mut c = Config::default();
        c.models.heavy = Some("opus".into());
        let t = card("Docs: x", "");
        assert_eq!(
            pick(&c, Role::Implementer, &t, 1).0.as_deref(),
            Some("opus")
        );
        c.models.heavy = None;
        c.models.standard = Some("sonnet".into());
        assert_eq!(pick(&c, Role::Planner, &t, 1).0.as_deref(), Some("sonnet"));
        assert_eq!(pick(&c, Role::Implementer, &t, 2).0, None);
        assert_eq!(choose(&Config::default(), Role::Planner, &t, 1).model, None);
    }

    #[test]
    fn a_profile_model_or_a_chosen_agent_overrides_the_tier() {
        let mut c = cfg();
        c.agents.insert(
            "web".into(),
            Profile {
                model: Some("custom".into()),
                ..Profile::default()
            },
        );
        c.agents.insert("plain".into(), Profile::default());
        let t = card("Add a flag", "");
        let web = c.for_agent("web").unwrap();
        let ch = choose(&web, Role::Implementer, &t, 2);
        assert_eq!((ch.tier, ch.model.as_deref()), (None, Some("custom")));
        let plain = c.for_agent("plain").unwrap();
        assert_eq!(
            choose(&plain, Role::Implementer, &t, 1).model.as_deref(),
            Some("sonnet")
        );
        let mut chosen = card("Add a flag", "");
        chosen.agent = Some("plain".into());
        assert_eq!(choose(&plain, Role::Implementer, &chosen, 2).tier, None);
    }
}
