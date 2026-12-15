//! Picks the agent CLI, provider, model and effort for a role and a card from
//! the `[[routing.routes]]` list (or the built-in default routes), skipping
//! routes that cannot run now, and says why. Pure: the caller describes what
//! is available.

use std::collections::BTreeMap;

use crate::config::{AgentKind, CardKind, CardSize, Config, Route, RouteRole, RouteWhen};
use crate::models::{checklist_folders, docs_text, path_words, LONG_BODY};
use crate::router::glob_match;

/// What is being routed.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub role: RouteRole,
    /// The card's title, then its body.
    pub text: String,
    /// Files the card touches.
    pub touches: Vec<String>,
    /// The 1-based attempt of this run.
    pub attempt: u32,
    /// A route name to pass over (a second opinion differs from the first).
    pub avoid: Option<String>,
}

/// What can run right now, built by the caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Availability {
    /// Agent CLIs that are installed.
    pub installed: Vec<AgentKind>,
    /// Providers with a stored key or a CLI login.
    pub providers: Vec<String>,
    /// Route name to the time (ms since the epoch) its usage limit lifts.
    pub cooling: BTreeMap<String, u64>,
    /// The current time (ms since the epoch).
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub route: String,
    pub agent: AgentKind,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// One line: the route, why it matched, and the routes skipped before it.
    pub reason: String,
}

/// The first matching, eligible route; `None` when nothing is left.
pub fn choose(cfg: &Config, req: &Request, avail: &Availability) -> Option<Choice> {
    let routes = if cfg.routing.routes.is_empty() {
        default_routes(cfg)
    } else {
        cfg.routing.routes.clone()
    };
    let signals = Signals::of(req);
    let mut skipped: Vec<String> = Vec::new();
    for r in &routes {
        let Some(why) = matches(&r.when, req, &signals) else {
            continue;
        };
        if let Some(skip) = skip_reason(r, req, avail) {
            skipped.push(format!("{} skipped: {skip}", r.name));
            continue;
        }
        let mut reason = skipped.join("; ");
        if !reason.is_empty() {
            reason.push_str("; ");
        }
        reason.push_str(&format!("{}: {why}", r.name));
        return Some(Choice {
            route: r.name.clone(),
            agent: r.agent,
            provider: r.provider.clone(),
            model: r.model.clone(),
            effort: r.effort.clone(),
            reason,
        });
    }
    None
}

fn skip_reason(r: &Route, req: &Request, avail: &Availability) -> Option<String> {
    if req.avoid.as_deref() == Some(r.name.as_str()) {
        return Some("avoided".into());
    }
    if !avail.installed.contains(&r.agent) {
        return Some(format!("{} CLI not installed", kind_name(r.agent)));
    }
    if let Some(p) = &r.provider {
        if !avail.providers.contains(p) {
            return Some(format!("no key for provider {p}"));
        }
    }
    match avail.cooling.get(&r.name) {
        Some(&until) if until > avail.now_ms => Some(format!("usage limit until {}", clock(until))),
        _ => None,
    }
}

fn kind_name(k: AgentKind) -> &'static str {
    match k {
        AgentKind::Claude => "claude",
        AgentKind::Codex => "codex",
        AgentKind::Agy => "agy",
        AgentKind::Amp => "amp",
        AgentKind::Cursor => "cursor",
    }
}

/// `HH:MM UTC` of a time in ms since the epoch.
fn clock(ms: u64) -> String {
    let secs = ms / 1000 % 86_400;
    format!("{:02}:{:02} UTC", secs / 3600, secs % 3600 / 60)
}

/// What the card text says about its size and kind.
struct Signals {
    size: CardSize,
    kind: CardKind,
}

impl Signals {
    fn of(req: &Request) -> Self {
        let (title, body) = req.text.split_once('\n').unwrap_or((&req.text, ""));
        let large = req.text.chars().count() > LONG_BODY || checklist_folders(body) >= 3;
        let size = if large {
            CardSize::Large
        } else if req.text.chars().count() <= 600 && req.touches.len() <= 1 {
            CardSize::Small
        } else {
            CardSize::Medium
        };
        let files: Vec<String> = if req.touches.is_empty() {
            path_words(&req.text)
        } else {
            req.touches.clone()
        };
        let lower = title.trim().to_lowercase();
        let kind = if docs_text(title, body)
            || (!files.is_empty() && files.iter().all(|f| f.ends_with(".md")))
        {
            CardKind::Docs
        } else if ["research", "investigate", "explore", "spike"]
            .iter()
            .any(|p| lower.starts_with(p))
        {
            CardKind::Research
        } else if !files.is_empty() && files.iter().all(|f| is_test(f)) {
            CardKind::Tests
        } else if files.iter().any(|f| is_frontend(f)) {
            CardKind::Frontend
        } else {
            CardKind::Code
        };
        Self { size, kind }
    }
}

/// The kind of card a request is about, as the route rules see it.
pub fn card_kind(card: &crate::board::Task) -> &'static str {
    let rq = request(RouteRole::Implementer, card, 1, None);
    Signals::of(&rq).kind.as_str()
}

fn is_test(f: &str) -> bool {
    let f = f.to_lowercase();
    f.starts_with("tests/")
        || f.contains("/tests/")
        || f.contains("test_")
        || f.contains(".test.")
        || f.contains("_test.")
        || f.contains(".spec.")
}

fn is_frontend(f: &str) -> bool {
    let f = f.to_lowercase();
    f.starts_with("web/")
        || f.starts_with("frontend/")
        || [".tsx", ".jsx", ".css", ".scss", ".html", ".vue", ".svelte"]
            .iter()
            .any(|e| f.ends_with(e))
}

/// `Some(why)` when every set condition holds. `why` names them.
fn matches(when: &RouteWhen, req: &Request, s: &Signals) -> Option<String> {
    let mut why: Vec<String> = Vec::new();
    if let Some(r) = when.role {
        if r != req.role {
            return None;
        }
        why.push(r.as_str().to_string());
    }
    if let Some(sz) = when.size {
        if sz != s.size {
            return None;
        }
        why.push(format!("{} card", sz.as_str()));
    }
    if let Some(k) = when.kind {
        if k != s.kind {
            return None;
        }
        why.push(format!("{} card", k.as_str()));
    }
    if !when.touches.is_empty() {
        let hit = req
            .touches
            .iter()
            .any(|f| when.touches.iter().any(|p| glob_match(p, f)));
        if !hit {
            return None;
        }
        why.push(format!("touches {}", when.touches.join(", ")));
    }
    if let Some(a) = when.attempt {
        if req.attempt < a {
            return None;
        }
        why.push(format!("attempt {} (from {a})", req.attempt));
    }
    Some(if why.is_empty() {
        "default".to_string()
    } else {
        why.join(", ")
    })
}

/// The routes used without `[routing]`: planning and docs on a light model,
/// a retry on a heavy model with high effort, everything else on `[agent]`.
fn default_routes(cfg: &Config) -> Vec<Route> {
    let kind = cfg.agent.kind;
    let (light, heavy) = match kind {
        AgentKind::Claude => (Some("haiku".to_string()), Some("opus".to_string())),
        AgentKind::Codex | AgentKind::Agy | AgentKind::Amp | AgentKind::Cursor => (None, None),
    };
    let light = cfg.models.light.clone().or(light);
    let heavy = cfg.models.heavy.clone().or(heavy);
    let route =
        |name: &str, model: Option<String>, effort: Option<String>, when: RouteWhen| Route {
            name: name.into(),
            agent: kind,
            provider: cfg.agent.provider.clone(),
            model,
            effort,
            when,
        };
    vec![
        route(
            "light-planner",
            light.clone().or(cfg.agent.model.clone()),
            cfg.agent.effort.clone(),
            RouteWhen {
                role: Some(RouteRole::Planner),
                ..RouteWhen::default()
            },
        ),
        route(
            "strong-retry",
            heavy.or(cfg.agent.model.clone()),
            Some("high".into()),
            RouteWhen {
                role: Some(RouteRole::Implementer),
                attempt: Some(2),
                ..RouteWhen::default()
            },
        ),
        route(
            "light-docs",
            light.or(cfg.agent.model.clone()),
            cfg.agent.effort.clone(),
            RouteWhen {
                role: Some(RouteRole::Implementer),
                kind: Some(CardKind::Docs),
                ..RouteWhen::default()
            },
        ),
        route(
            "standard",
            cfg.agent.model.clone(),
            cfg.agent.effort.clone(),
            RouteWhen::default(),
        ),
    ]
}

/// The command that speaks `kind`'s protocol, when a route changes the CLI.
pub fn default_command(kind: AgentKind) -> &'static str {
    kind_name(kind)
}

/// What can run now, in one place: the CLIs the catalog found, the providers
/// with a stored key, and the routes cooling down.
pub fn availability(
    reg: Option<&crate::projects::Registry>,
    catalog: &[crate::catalog::Entry],
    cooling: BTreeMap<String, u64>,
    now_ms: u64,
) -> Availability {
    Availability {
        installed: catalog.iter().filter(|e| e.found).map(|e| e.kind).collect(),
        providers: reg
            .map(|r| {
                crate::providers::PROVIDERS
                    .iter()
                    .filter(|p| r.provider_key(p.id).is_some())
                    .map(|p| p.id.to_string())
                    .collect()
            })
            .unwrap_or_default(),
        cooling,
        now_ms,
    }
}

/// Whether routes pick the agent for `role` on `card`. They do when the
/// project has `[[routing.routes]]`. Without them the old rules stay when a
/// card's own agent, a profile's model or the `[models]` tiers already fix it.
pub fn active(cfg: &Config, role: RouteRole, card: &crate::board::Task) -> bool {
    if !cfg.routing.routes.is_empty() {
        return true;
    }
    let m = &cfg.models;
    if m.light.is_some() || m.standard.is_some() || m.heavy.is_some() {
        return false;
    }
    if role == RouteRole::Implementer && card.agent.is_some() {
        return false;
    }
    !cfg.role
        .as_ref()
        .is_some_and(|r| cfg.profile(&r.name).is_some_and(|p| p.model.is_some()))
}

/// The request for `card` in `role`.
pub fn request(
    role: RouteRole,
    card: &crate::board::Task,
    attempt: u32,
    avoid: Option<&str>,
) -> Request {
    Request {
        role,
        text: format!("{}\n{}", card.title, card.body),
        touches: card.touches.clone(),
        attempt,
        avoid: avoid.map(String::from),
    }
}

/// [`choose`] for the agent `cfg` runs: its own CLI and provider count as
/// available, since the project configured them.
pub fn pick(cfg: &Config, req: &Request, avail: &Availability) -> Option<Choice> {
    let mut a = avail.clone();
    if !a.installed.contains(&cfg.agent.kind) {
        a.installed.push(cfg.agent.kind);
    }
    if let Some(p) = &cfg.agent.provider {
        if !a.providers.contains(p) {
            a.providers.push(p.clone());
        }
    }
    choose(cfg, req, &a)
}

/// A second opinion: a route other than `avoid` when one is eligible, else
/// the same route.
pub fn pick_other(cfg: &Config, req: &Request, avail: &Availability) -> Option<Choice> {
    pick(cfg, req, avail).or_else(|| {
        let same = Request {
            avoid: None,
            ..req.clone()
        };
        pick(cfg, &same, avail)
    })
}

/// Makes `agent` run the route `c`. The provider's key goes to this config
/// only; a route with no provider hands over none.
pub fn apply(
    agent: &mut crate::config::AgentConfig,
    c: &Choice,
    reg: Option<&crate::projects::Registry>,
) {
    if agent.kind != c.agent {
        agent.kind = c.agent;
        agent.command = default_command(c.agent).into();
        agent.extra_args.clear();
        agent.model = None;
        agent.effort = None;
    }
    if c.model.is_some() {
        agent.model = c.model.clone();
    }
    if c.effort.is_some() {
        agent.effort = c.effort.clone();
    }
    agent.provider = c.provider.clone();
    agent.load_provider_key(reg);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_sets_the_route_and_only_its_providers_key() {
        let mut a = Config::default().agent;
        a.provider = Some("anthropic".into());
        let c = Choice {
            route: "r".into(),
            agent: AgentKind::Codex,
            provider: None,
            model: Some("gpt-5".into()),
            effort: Some("high".into()),
            reason: String::new(),
        };
        apply(&mut a, &c, None);
        assert_eq!(a.kind, AgentKind::Codex);
        assert_eq!(a.command, "codex");
        assert_eq!(a.model.as_deref(), Some("gpt-5"));
        assert_eq!(a.effort.as_deref(), Some("high"));
        assert_eq!(a.provider, None);
        assert!(a.provider_env.0.is_empty());
    }

    #[test]
    fn pick_other_prefers_a_different_route_and_falls_back_to_the_same() {
        let c = cfg(ROUTES);
        let avail = Availability {
            installed: vec![AgentKind::Claude, AgentKind::Codex],
            ..all()
        };
        let mut r = req(RouteRole::Reviewer, "text");
        r.avoid = Some("reviewer".into());
        let other = pick_other(&c, &r, &avail).unwrap();
        assert_ne!(other.route, "reviewer");
        let one = cfg("[[routing.routes]]\nname = \"only\"\nagent = \"claude\"");
        r.avoid = Some("only".into());
        assert_eq!(pick_other(&one, &r, &avail).unwrap().route, "only");
    }

    #[test]
    fn active_follows_routes_tiers_and_fixed_agents() {
        let card = crate::board::Task::new("p", "t", "", crate::board::Column::Ready, 1.0);
        assert!(active(&Config::default(), RouteRole::Implementer, &card));
        assert!(!active(
            &cfg("[models]\nstandard = \"m\""),
            RouteRole::Implementer,
            &card
        ));
        assert!(active(
            &cfg(
                "[models]\nstandard = \"m\"\n[[routing.routes]]\nname = \"a\"\nagent = \"claude\""
            ),
            RouteRole::Implementer,
            &card
        ));
        let mut fixed = card.clone();
        fixed.agent = Some("x".into());
        assert!(!active(&Config::default(), RouteRole::Implementer, &fixed));
    }

    fn req(role: RouteRole, text: &str) -> Request {
        Request {
            role,
            text: text.into(),
            touches: Vec::new(),
            attempt: 1,
            avoid: None,
        }
    }

    fn all() -> Availability {
        Availability {
            installed: vec![AgentKind::Claude, AgentKind::Codex],
            providers: vec!["openai".into()],
            cooling: BTreeMap::new(),
            now_ms: 1_000,
        }
    }

    fn cfg(toml: &str) -> Config {
        Config::parse(toml).unwrap()
    }

    fn name(c: &Config, r: &Request, a: &Availability) -> Option<String> {
        choose(c, r, a).map(|c| c.route)
    }

    const ROUTES: &str = r#"
[[routing.routes]]
name = "planner"
agent = "claude"
model = "haiku"
when = { role = "planner" }
[[routing.routes]]
name = "reviewer"
agent = "codex"
when = { role = "reviewer" }
[[routing.routes]]
name = "chat"
agent = "claude"
when = { role = "chat" }
[[routing.routes]]
name = "large"
agent = "claude"
when = { size = "large" }
[[routing.routes]]
name = "small"
agent = "claude"
when = { size = "small", kind = "code" }
[[routing.routes]]
name = "docs"
agent = "claude"
when = { kind = "docs" }
[[routing.routes]]
name = "tests"
agent = "claude"
when = { kind = "tests" }
[[routing.routes]]
name = "frontend"
agent = "claude"
when = { kind = "frontend" }
[[routing.routes]]
name = "research"
agent = "claude"
when = { kind = "research" }
[[routing.routes]]
name = "retry"
agent = "claude"
when = { attempt = 2 }
[[routing.routes]]
name = "api"
agent = "claude"
when = { touches = ["src/api/**"] }
[[routing.routes]]
name = "rest"
agent = "claude"
"#;

    #[test]
    fn conditions_match_each_field() {
        let c = cfg(ROUTES);
        let a = all();
        let n = |r: &Request| name(&c, r, &a).unwrap();
        assert_eq!(n(&req(RouteRole::Planner, "x")), "planner");
        assert_eq!(n(&req(RouteRole::Reviewer, "x")), "reviewer");
        assert_eq!(n(&req(RouteRole::Chat, "x")), "chat");
        assert_eq!(n(&req(RouteRole::Implementer, &"x".repeat(4001))), "large");
        assert_eq!(
            n(&req(RouteRole::Implementer, "Add a flag\nin src/a.rs")),
            "small"
        );
        assert_eq!(n(&req(RouteRole::Implementer, "Docs: explain")), "docs");
        assert_eq!(
            n(&req(
                RouteRole::Implementer,
                "Cover\nadd tests/a.rs and tests/b.rs"
            )),
            "tests"
        );
        let medium = format!("Build\n{} web/app.tsx", "x ".repeat(400));
        assert_eq!(n(&req(RouteRole::Implementer, &medium)), "frontend");
        assert_eq!(
            n(&req(RouteRole::Implementer, "Research options")),
            "research"
        );
        let mut retry = req(RouteRole::Implementer, &format!("Do\n{}", "x ".repeat(400)));
        retry.attempt = 2;
        assert_eq!(n(&retry), "retry");
        retry.attempt = 3;
        assert_eq!(n(&retry), "retry");
        retry.attempt = 1;
        assert_eq!(n(&retry), "rest");
        retry.touches = vec!["src/api/users.rs".into()];
        assert_eq!(n(&retry), "api");
        retry.touches = vec!["src/other.rs".into()];
        assert_eq!(n(&retry), "rest");
    }

    #[test]
    fn defaults_per_role_and_attempt() {
        let c = Config::default();
        let a = all();
        let mut r = req(RouteRole::Implementer, "Add a flag\nin src/main.rs");
        let ch = choose(&c, &r, &a).unwrap();
        assert_eq!(
            (ch.agent, ch.model.clone(), ch.effort.clone()),
            (c.agent.kind, c.agent.model.clone(), c.agent.effort.clone())
        );
        assert_eq!(ch.route, "standard");
        let mut with_model = c.clone();
        with_model.agent.model = Some("sonnet".into());
        assert_eq!(
            choose(&with_model, &r, &a).unwrap().model.as_deref(),
            Some("sonnet")
        );
        let p = choose(&c, &req(RouteRole::Planner, "x"), &a).unwrap();
        assert_eq!(
            (p.route.as_str(), p.model.as_deref()),
            ("light-planner", Some("haiku"))
        );
        let d = choose(&c, &req(RouteRole::Implementer, "Docs: x"), &a).unwrap();
        assert_eq!(
            (d.route.as_str(), d.model.as_deref()),
            ("light-docs", Some("haiku"))
        );
        assert_eq!(
            name(&c, &req(RouteRole::Reviewer, "x"), &a).unwrap(),
            "standard"
        );
        assert_eq!(
            name(&c, &req(RouteRole::Chat, "x"), &a).unwrap(),
            "standard"
        );
        r.attempt = 2;
        let s = choose(&c, &r, &a).unwrap();
        assert_eq!(
            (s.route.as_str(), s.model.as_deref(), s.effort.as_deref()),
            ("strong-retry", Some("opus"), Some("high"))
        );
        // [models] tiers feed the default routes.
        let mut tiers = c.clone();
        tiers.models.heavy = Some("big".into());
        assert_eq!(
            choose(&tiers, &r, &a).unwrap().model.as_deref(),
            Some("big")
        );
    }

    #[test]
    fn a_missing_cli_is_skipped_and_named() {
        let c = cfg(ROUTES);
        let mut a = all();
        a.installed = vec![AgentKind::Claude];
        let ch = choose(&c, &req(RouteRole::Reviewer, "x"), &a).unwrap();
        assert_eq!(ch.route, "small");
        assert!(
            ch.reason
                .contains("reviewer skipped: codex CLI not installed"),
            "{}",
            ch.reason
        );
    }

    #[test]
    fn a_missing_key_is_skipped_and_named() {
        let c = cfg(
            "[[routing.routes]]\nname = \"gpt\"\nagent = \"codex\"\nprovider = \"openai\"\n[[routing.routes]]\nname = \"fallback\"\nagent = \"claude\"\n",
        );
        let mut a = all();
        a.providers.clear();
        let ch = choose(&c, &req(RouteRole::Implementer, "x"), &a).unwrap();
        assert_eq!(ch.route, "fallback");
        assert!(ch
            .reason
            .contains("gpt skipped: no key for provider openai"));
        assert_eq!(
            choose(&c, &req(RouteRole::Implementer, "x"), &all())
                .unwrap()
                .route,
            "gpt"
        );
    }

    #[test]
    fn a_route_cooling_down_is_skipped_until_its_time() {
        let c = cfg(
            "[[routing.routes]]\nname = \"claude-strong\"\nagent = \"claude\"\n[[routing.routes]]\nname = \"other\"\nagent = \"codex\"\n",
        );
        let mut a = all();
        a.cooling.insert("claude-strong".into(), 14 * 3_600_000);
        let r = req(RouteRole::Implementer, "x");
        let ch = choose(&c, &r, &a).unwrap();
        assert_eq!(ch.route, "other");
        assert!(
            ch.reason
                .contains("claude-strong skipped: usage limit until 14:00 UTC"),
            "{}",
            ch.reason
        );
        a.now_ms = 15 * 3_600_000;
        assert_eq!(choose(&c, &r, &a).unwrap().route, "claude-strong");
    }

    #[test]
    fn avoid_takes_the_first_eligible_route_that_differs() {
        let c = cfg(
            "[[routing.routes]]\nname = \"a\"\nagent = \"claude\"\n[[routing.routes]]\nname = \"b\"\nagent = \"codex\"\n",
        );
        let mut r = req(RouteRole::Reviewer, "x");
        r.avoid = Some("a".into());
        let ch = choose(&c, &r, &all()).unwrap();
        assert_eq!(ch.route, "b");
        assert!(ch.reason.contains("a skipped: avoided"));
        r.avoid = Some("b".into());
        assert_eq!(choose(&c, &r, &all()).unwrap().route, "a");
        r.avoid = Some("zzz".into());
        assert_eq!(choose(&c, &r, &all()).unwrap().route, "a");
    }

    #[test]
    fn nothing_eligible_is_none() {
        let c = cfg(
            "[[routing.routes]]\nname = \"a\"\nagent = \"claude\"\n[[routing.routes]]\nname = \"b\"\nagent = \"codex\"\nwhen = { role = \"planner\" }\n",
        );
        let none = Availability::default();
        assert_eq!(choose(&c, &req(RouteRole::Implementer, "x"), &none), None);
        let mut r = req(RouteRole::Implementer, "x");
        r.avoid = Some("a".into());
        assert_eq!(choose(&c, &r, &all()), None);
        assert_eq!(
            choose(&Config::default(), &req(RouteRole::Planner, "x"), &none),
            None
        );
    }
}
