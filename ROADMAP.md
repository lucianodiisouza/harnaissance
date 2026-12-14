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
- ✅ `harn eval` with a versioned suite (by harn)
- ✅ Suite of 5 cases, each with a check that proves the task was done
- ✅ Baseline: 5/5 passed, 4.57M tokens, $1.92 (Sonnet)
- ✅ Hash index (`.harn/index.json`, git blob ids, symbols per language) and `harn index` (by harn)
- ✅ Generated `.harn/index.md` (repo map, never committed) in the context pack (by harn)
- ✅ Eval against the baseline: −13% turns, −11% tokens, −3% cost (see evals/BASELINE.md)
- ✅ Record the agent's tool calls and per-turn usage in the run log (by harn)
- ✅ `fixes` (cargo fmt) before the checks; prompt: don't re-run the checks, batch edits. Seed → now: −27% turns, −29% tokens, −14% cost
- ⬜ Context pack v2: send relevant slices instead of whole files, using the index
- ⬜ Eval again; record

## Board · where the work is organized 🔄

The web app is the place to run harn, not a log viewer. One server (`harn serve`) manages several projects (git repos); each project has its own kanban board, and an "All" board shows every project's cards together.

- ✅ Project registry (`~/.harn/projects.json`, `HARN_HOME` overrides): add a repo by path, remove it
- ✅ Tasks per project in `<repo>/.harn/board/` (never committed): title, body, status, order, branch, runs, cost
- ✅ Columns: Backlog → Ready → Running → Review → Done, plus Failed. Backlog is free to edit; Ready is the queue
- ✅ `harn serve`: HTTP API over projects, tasks, runs and evals, plus a worker that takes Ready tasks in order, up to `max_parallel` agents at once
- ✅ Review: diff of the branch against its base; merge, discard, or retry
- ✅ Board UI: drag cards between columns and within one, create and edit tasks, live card for running tasks, run detail (feed, checks, tools, context per turn)
- ✅ Config screen: the project's `harn.toml` (checks, fixes, model, attempts) and the server's `max_parallel`
- ⬜ Integrations as task sources (Linear, Jira, Monday): tasks carry `source` and `externalId` from day one
- ✅ Light theme: Dark · Light · System in Settings (default: System), kept in the browser

## Agents · roles and a pipeline per card 🔄

A role is not a persona: it is what the agent gets and may do. Profiles live in `harn.toml` under `[agents.<name>]` (prompt, model, tools, checks, skill files) and are picked per card. Built-in `planner` and `reviewer` work without config.

- ✅ Agent profiles in `harn.toml`, chosen per card (`harn run --agent <name>`)
- ✅ Reviewer agent after the checks pass: reads the diff, approves or sends comments back to the implementer (`[review]`, rounds limited)
- ✅ Request changes from the board: a comment sends the card back to Ready and the agent continues on the same branch
- ✅ Planner agent on Backlog cards: rewrites the card as a spec with a done criterion, splits big ones into subtasks
- ✅ Pipeline in the run log and on the board: who did what (planner, implementer, reviewer), with cost per role
- ⬜ Subtasks with dependencies run in parallel, each on its own branch, merged in order
- ⬜ Router: pick the profile from the card's text and the files it touches
- ⬜ Eval: implementer alone vs implementer + reviewer (bugs caught, attempts, cost)

## Conversation and mobile 🔄

- ✅ Card conversation: one thread per card with your messages, the planner's spec, each run's summary, the reviewer's comments and status changes. A message goes to whoever holds the card (planner in Backlog, change request in Review, fix in Failed)
- ✅ Mobile layout: one column at a time with a column switcher, full-screen card thread
- ✅ Project chat ("harn" itself) with past sessions: create and move cards, ask what is running, what it cost; its tools are harn's API, it does not touch code
- ⬜ Installable (PWA) and a notification when a card reaches Review
- ⬜ Remote access, pluggable: more than one provider at a time, each with its own auth story. Evaluated in [docs/remote-access.md](docs/remote-access.md): default to Tailscale (`serve` mode); harn needs a shared-token check in `serve.rs::route` before any exposure beyond `localhost`. Update: that prerequisite is now built (`[auth]` modes `password`/`proxy`, setup token, sessions, TOTP, API tokens); the VPS deployment recipe is in [docs/deploying-vps.md](docs/deploying-vps.md)

## Stage 2 · it runs on its own 🔄

- ✅ Autopilot per project (`[autopilot]`): planned cards queue themselves, approved cards merge themselves
- ✅ Stuck-agent detector: a call is stopped after `timeout_minutes`, or `idle_minutes` without output
- ✅ Spending limits: a cost cap per card (`max_cost_usd`) and a budget for the last 24 hours (Settings)
- ✅ Usage limits: a card that hits the provider's limit goes back to Ready and the worker waits for the reset (or backs off 15, 30, 60 minutes)
- ✅ A server restart puts autopilot cards back in Ready instead of Failed
- ✅ Land as a pull request instead of a local merge (`land = "pr"`)
- ⬜ A goal for the project chat to break into cards on a schedule, so the backlog refills itself
- ⬜ Run as a service (launchd on macOS, systemd on a VPS) and keep the Mac awake while cards run
- ⬜ A push notification when something needs a person; a morning summary of the night
- ⬜ Resume a card killed by a restart on its own branch instead of starting over

## Stage 3 · it builds itself in parallel ⬜

- ⬜ Plan as a graph of tasks with dependencies
- ⬜ Several worktrees and agents at once, with a queue
- ⬜ Other agents besides Claude Code (Codex…)

## Stage 4 · it reviews itself on its own screen ⬜

- ✅ First dashboard (`web/`, Vite + React): runs, run detail with live feed, eval history. Superseded by the board
- ⬜ Inbox where its PRs about itself are approved
- ⬜ VPS mode: Docker Compose, Postgres

## Small follow-ups

- ⬜ Resolve `--suite` relative to the repo root, not the current directory
- ⬜ Version the task texts given to harn (today in the untracked `.harn/tasks/`)
- ⬜ Index: `const fn` is recorded as a `const` named `fn`; `pub(super)` is not stripped
