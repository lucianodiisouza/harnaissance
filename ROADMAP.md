# Roadmap

Harnaissance builds itself: a hand-written seed, then every task goes through `harn`. Commits written by harn start with `harn:`. Measurements live in [evals/BASELINE.md](evals/BASELINE.md).

Legend: ✅ done · 🔄 in progress · ⬜ to do

## Stage 0 · the seed (by hand) ✅

- ✅ `harn run "task"`: worktree + `harn/<slug>` branch, context pack (rules file + files named in the task), `claude -p`, executable checks from `harn.toml`, retry with compressed errors, one commit per verified step, summary with tokens and cost
- ✅ JSONL run log in `.harn/runs/`
- ✅ End-to-end test with a fake agent, CI (fmt, build, clippy, test)
- ✅ Live feed of the agent's actions (`stream-json`)
- ✅ Drops the parent Claude Code session's `CLAUDE*` env when nested
- ✅ First task done by harn on itself: `--max-attempts`

## Stage 1 · it builds its own economy 🔄

Goal: cut tokens per task, measured by the eval suite.

- ✅ `harn run --base <rev>` (by harn)
- ✅ `harn eval` with a versioned suite (by harn); `--suite` resolves against the repo root
- ✅ Suite of 5 cases, each with a check that proves the task was done (a sixth, `max-cost-flag`, compares review on vs off)
- ✅ Baseline: 5/5 passed, 4.57M tokens, $1.92 (Sonnet)
- ✅ Hash index (`.harn/index.json`, git blob ids, symbols per language) and `harn index` (by harn); `const fn` and `pub(...)` are handled
- ✅ Generated `.harn/index.md` (repo map, never committed) in the context pack (by harn)
- ✅ Eval against the baseline: −13% turns, −11% tokens, −3% cost (see evals/BASELINE.md)
- ✅ Record the agent's tool calls and per-turn usage in the run log (by harn)
- ✅ `fixes` (cargo fmt) before the checks; prompt: don't re-run the checks, batch edits. Seed → now: −27% turns, −29% tokens, −14% cost
- ✅ Context pack v2: files named in the task are sliced by the matched symbol (`context.rs`)
- ⬜ Eval again with context pack v2 and record it in `evals/BASELINE.md` (card #87)

## Board · where the work is organized ✅

The web app is the place to run harn, not a log viewer. One server (`harn serve`) manages several projects (git repos); each project has its own kanban board, and an "All" board shows every project's cards together.

- ✅ Project registry (`~/.harn/projects.json`, `HARN_HOME` overrides): add a repo by path, remove it
- ✅ Tasks per project in `<repo>/.harn/board/` (never committed): title, body, status, order, branch, runs, cost
- ✅ Columns: Backlog → Ready → Running → Review → Done, plus Failed. Backlog is free to edit; Ready is the queue
- ✅ `harn serve`: HTTP API over projects, tasks, runs and evals, plus a worker that takes Ready tasks in order, up to `max_parallel` agents at once, round-robin across projects
- ✅ Review: diff of the branch against its base; merge, discard, or retry
- ✅ Board UI: drag cards between columns and within one, create and edit tasks, live card for running tasks, run detail (feed, checks, tools, context per turn)
- ✅ Config screen: the project's `harn.toml` (checks, fixes, model, attempts, autopilot and limits) and the server's `max_parallel`
- ✅ Light theme: Dark · Light · System in Settings (default: System), kept in the browser
- ✅ Card numbers (`[board] prefix`), priority, epics (never run, close with their cards), search, filters, sort and Team view
- ✅ Card dependencies (`depends_on`): edited in the card, validated, enforced by the queue; cards touching the same files do not run at once (`board.rs`)
- ✅ Groups: several repos as one product, a combined board, shared context files for agents, cross-project `depends_on`, and a planner that splits a group card into per-repo cards (`projects.rs`)
- ✅ Add project: pick from found repositories, browse folders, paste a path or drop a folder (`browse.rs`); inspect the repo and propose `harn.toml` from its stacks (`inspect.rs`); sidebar preferences (`sidebar.rs`)
- ✅ Start a project from an empty folder: commit, register, queue a setup card (`start.rs`)
- ✅ Propose checks for projects that have none, for a person to accept (`inspect.rs`)
- ✅ Error log: harn's own errors are grouped and can be filed as cards (`errlog.rs`)
- ⬜ Integrations as task sources (Linear, Jira, Monday): cards carry `source` and `externalId` through the API and board, but no integration pulls tasks yet (card #86)

## Agents · roles and a pipeline per card 🔄

A role is not a persona: it is what the agent gets and may do. Profiles live in `harn.toml` under `[agents.<name>]` (prompt, model, tools, checks, skill files, env, `paths`) and are picked per card. Built-in `planner` and `reviewer` work without config.

- ✅ Agent profiles in `harn.toml`, chosen per card (`harn run --agent <name>`)
- ✅ Reviewer agent after the checks pass: reads the diff, approves or sends comments back to the implementer (`[review]`, rounds limited)
- ✅ Request changes from the board: a comment sends the card back to Ready and the agent continues on the same branch
- ✅ Planner agent on Backlog cards: rewrites the card as a spec with a done criterion, splits big ones into subtasks
- ✅ Pipeline in the run log and on the board: who did what (planner, implementer, reviewer), with cost per role
- ✅ Subtasks with dependencies run on their own branches, in order; the planner proposes dependencies by card number
- ✅ Other agents besides Claude Code: an `Adapter` trait with Claude and Codex adapters (`agent.rs`)
- ✅ Permissions: the sandbox and auto mode, refused commands shown on the card ("Blocked by permissions") with an Allow button that writes the rule (`.harn/allow.toml`)
- ✅ Approver: with `approver = "jev"`, shell calls no rule covers are judged by TypeSafe AI's Jev via OpenRouter; every verdict is in the run log (`approver.rs`, README)
- ✅ Research profile with web search and fetch
- 🔄 Router: `router.rs` picks a profile from the files named in the card, using the profile's `paths`, when a card is created or planned. Not done: picking from the card's text alone, and no eval of it
- ⬜ Eval: implementer alone vs implementer + reviewer. The `max-cost-flag` case and `harn eval --review` exist, but the one run (see evals/BASELINE.md) did not show the reviewer catching anything; needs a harder case (card #87)

## Conversation and mobile ✅

- ✅ Card conversation: one thread per card with your messages, the planner's spec, each run's summary, the reviewer's comments and status changes. A message goes to whoever holds the card (planner in Backlog, change request in Review, fix in Failed); a comment while a card runs is kept and sent when the run ends
- ✅ Mobile layout: one column at a time with a column switcher, full-screen card thread
- ✅ Project chat ("harn" itself) with past sessions: create and move cards, ask what is running, what it cost; its tools are harn's API, it does not touch code. A product-sized request becomes an epic or goes to the planner (`assistant.rs`)
- ✅ Installable (PWA: `web/public/manifest.webmanifest`, `sw.js`)
- ✅ Push notifications when a card reaches Review or Failed (`push.rs`, toggle in Settings)
- ✅ Remote access, pluggable: evaluated in [docs/remote-access.md](docs/remote-access.md); auth modes `password`, `oidc` and `proxy`, with provider setup in [docs/auth-providers.md](docs/auth-providers.md) and a VPS recipe in [docs/deploying-vps.md](docs/deploying-vps.md)
- ✅ Auth for `harn serve` (`auth.rs`): setup token, password and sessions with CSRF, login backoff, TOTP with recovery codes, API tokens, loopback Host/Origin guard
- ✅ Login providers: OIDC (Google, Authentik…, `oidc.rs`), GitHub OAuth with user, org and team allowlists (`github.rs`), trusted-proxy auth including the Cloudflare Access JWT (`cfaccess.rs`); the login page offers only what is configured

## Stage 2 · it runs on its own ✅

- ✅ Autopilot per project (`[autopilot]`): planned cards queue themselves, approved cards merge themselves; it plans the Backlog as the queue runs dry
- ✅ Stuck-agent detector: a call is stopped after `timeout_minutes`, or `idle_minutes` without output
- ✅ Spending limits: a cost cap per card (`max_cost_usd`) and a budget for the last 24 hours (Settings)
- ✅ Usage limits: a card that hits the provider's limit goes back to Ready and the worker waits for the reset (or backs off 15, 30, 60 minutes)
- ✅ Finish mode: near the plan's limit, in-flight work finishes and fresh cards are held back, with a banner and an override (`finish.rs`)
- ✅ A server restart resumes autopilot cards on their own branch, and falls back to a clean start if the worktree is gone
- ✅ Land as a pull request instead of a local merge (`land = "pr"`, `land.rs`, `gh.rs`); failed lands are classified, conflicts are rebased and requeued, transient errors retry with backoff
- ✅ Merging holds when a project has no checks (autopilot waits for a person)
- ✅ Push to the remote after a merge: `[autopilot] push = auto | manual | off`
- ✅ A standing goal for the project chat to break into cards on a schedule, so the backlog refills itself (`[autopilot] goal`, `goal_every_minutes`)
- ✅ Run as a service (launchd on macOS, systemd on a VPS: `harn service install`, `service.rs`) and keep the Mac awake while cards run (`power.rs`)
- ✅ Versioned builds: `~/.harn/versions`, update from the app gated on checks and evals, `harn rollback` (`versions.rs`, `update.rs`)
- ✅ Daily digest: a push with a summary of the night, at a chosen hour (Settings)
- ✅ Review-only mode: the worker runs only cards sent back from Review

## Stage 3 · it builds itself in parallel ✅

- ✅ Plan as a graph of tasks with dependencies
- ✅ Several worktrees and agents at once, with a queue
- ✅ Other agents besides Claude Code (Codex adapter)

## Stage 4 · it reviews itself on its own screen ✅

- ✅ First dashboard (`web/`, Vite + React): runs, run detail with live feed, eval history. Superseded by the board
- ✅ Inbox where harn's PRs about itself are listed with their checks and merged (`inbox.rs`, `gh.rs`; PR status and landed commit shown on the card)
- ✅ VPS mode: `Dockerfile`, `docker-compose.yml`, and the project registry, groups, settings and spend in Postgres when `DATABASE_URL` is set (`projects.rs` `Backend::Postgres`, `packaging/postgres/schema.sql`). Cards, chats and run logs stay on the filesystem next to each repo

## Next

What is really left, as board cards:

- ⬜ #71 From one request to a verified deploy: deploy (#73), verify (#74), secrets (#75), approvals (#76)
- ⬜ #77 Ask before building when the scope is unclear: with #78, #79, #80, #81
- ⬜ #82 Fewer permission blocks: with #83, #84
- ⬜ #86 Task sources: pull cards from Linear, Jira, Monday
- ⬜ #89 Disk use: worktrees and logs
- ⬜ #90 Harness parity: containers (#91, documented in the README), memory (#93), retrieval (#94), model per card (#95), team triggers (#96), benchmark (#97)
- ⬜ #87 Re-run the evals (context pack v2, reviewer on vs off) and update `evals/BASELINE.md`

## Small follow-ups

- ✅ Resolve `--suite` relative to the repo root, not the current directory
- ✅ Version the task texts given to harn (now tracked in `docs/tasks/`)
- ✅ Index: `const fn` and `pub(super)` are handled
