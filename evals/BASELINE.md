# Eval baselines

Numbers from `harn eval` on `evals/suite.toml`. Cost is what Claude Code reports in its JSON result (API-equivalent). Every turn re-reads the whole conversation, so most tokens are cache reads.

## 2026-12-01 · seed context pack (rules file + files named in the task)

harn `53a0680`, agent `claude` with `model = "sonnet"`, `max_attempts = 3`.

| case | status | attempts | turns | tokens | output | cache write | cost (USD) | time |
|---|---|---|---|---|---|---|---|---|
| max-attempts-flag | passed | 1 | 14 | 579,556 | 2,870 | 28,300 | 0.2527 | 68 s |
| base-option | passed | 1 | 20 | 1,037,630 | 7,024 | 44,949 | 0.4484 | 105 s |
| run-dry-run | passed | 1 | 18 | 870,768 | 5,725 | 35,771 | 0.3673 | 101 s |
| eval-list | passed | 1 | 13 | 580,244 | 4,440 | 30,230 | 0.2755 | 117 s |
| quiet-flag | passed | 1 | 26 | 1,505,847 | 7,529 | 52,479 | 0.5755 | 128 s |
| **total** | **5/5** | 5 | 91 | 4,574,045 | 27,588 | 191,729 | **1.9194** | 8 min 41 s |

Read: cost tracks turns. Each turn re-reads ~30–60k tokens of context, so cutting turns (the agent re-reading files it was already given, running the build to explore) is the main lever.

## 2026-12-01 · + repository map (`.harn/index.md`) in the context pack

harn `26b80a1`, same agent and settings. One run per case, so expect noise of the same order as the differences.

| case | status | turns | tokens | cost (USD) | vs. seed |
|---|---|---|---|---|---|
| max-attempts-flag | passed | 10 (14) | 407,012 | 0.2238 | −30% tokens |
| base-option | passed | 16 (20) | 874,193 | 0.4114 | −16% tokens |
| run-dry-run | passed | 16 (18) | 820,167 | 0.4034 | −6% tokens |
| eval-list | passed | 11 (13) | 459,856 | 0.2400 | −21% tokens |
| quiet-flag | passed | 26 (26) | 1,489,036 | 0.5922 | −1% tokens |
| **total** | **5/5** | **79 (91)** | **4,050,264** | **1.8698** | **−13% turns, −11% tokens, −3% cost** |

Read: the map removes some exploration turns, so tokens drop, but cost barely moves: each run writes a slightly bigger prompt to cache, and output (the expensive part per token) is unchanged. Next lever: see where the remaining turns go (the run log does not record tool calls yet).

## 2026-12-01 · same pack, first run with tool calls recorded

harn `8fb973a`. 5/5 passed, 79 turns, 4,278,384 tokens, $1.5940 (−17% cost vs. seed; same pack as the previous run, so the gap is mostly run-to-run noise).

Where the 102 tool calls went: 33 edits, 27 `cargo` commands, 18 file reads (4 of them files already in the context), 1 other. Findings:

- The agent re-runs every check itself (fmt, build, clippy, test, the proof check) before finishing, although harn runs them right after: about a third of all turns.
- 4 of 5 cases spend 1–2 turns on `cargo fmt --check` failing and then `cargo fmt`.
- The test files (`crates/harn/tests/*.rs`) and `git.rs`/`run.rs` are read in most cases without being in the pack.
- Edits mostly go one per turn.

## 2026-12-01 · + `cargo fmt` as an automatic fix, prompt says not to re-run the checks

harn `844549f`. 5/5 passed, all on the first attempt.

| case | turns (seed) | tokens | cost (USD) | cargo calls by the agent (previous run) |
|---|---|---|---|---|
| max-attempts-flag | 7 (14) | 258,207 | 0.1780 | 1 (4) |
| base-option | 14 (20) | 757,637 | 0.4000 | 3 (7) |
| run-dry-run | 14 (18) | 735,214 | 0.3500 | 3 (6) |
| eval-list | 6 (13) | 264,990 | 0.1820 | 1 (4) |
| quiet-flag | 25 (26) | 1,241,110 | 0.5480 | 6 (6) |
| **total** | **66 (91)** | **3,257,158** | **1.6578** | **14 (27)** |

Against the seed: −27% turns, −29% tokens, −14% cost, no extra attempts. Cost falls less than tokens because cache writes and output tokens, the pricier parts, barely change; `quiet-flag` (the case that touches the most files) ignored the instruction.

## 2026-12-01 · review on vs off on the planted-defect case

`evals/suite.toml` gained `max-cost-flag`, a case whose task text only states the easy part (`0` means no cap, matching the harn.toml default) and leaves the edge case — a negative value must be rejected before any worktree is created — to be inferred from the validation `Config::load` already does for `max_cost_usd` in harn.toml. An agent that copies the existing `--max-attempts`/`--base` pattern without adding that validation passes `cargo test` but fails the suite's own `cargo run -q -- run --max-cost=-1 ... | grep -qi error` / `test ! -e .harn/worktrees/...` checks, which is the kind of gap `[review]` is meant to catch before it reaches Review.

`harn eval` now takes `--review <true|false>` to override `[review].enabled` from harn.toml for exactly this comparison, and `CaseReport`/the eval table gained a `review` column (reviewer round count, blank when review was off), so the two runs below can be read without opening `.harn/evals/*.jsonl`.

Commands:
```
harn eval --case max-cost-flag --review false
harn eval --case max-cost-flag --review true
```

| run | case | status | attempts | review | tokens | cost (USD) |
|---|---|---|---|---|---|---|
| review off | max-cost-flag | passed | 1 | — | 1,073,489 | 0.4511 |
| review on | max-cost-flag | passed | 1 | 1 (approve) | 1,397,309 | 0.6168 |

Read: on this run, the reviewer did not catch the planted gap, because there was nothing to catch — both the review-off and the review-on implementer added the negative-value check on the first attempt without being told to, so `max-cost-flag` passed on attempt 1 either way. The review-on column above is the one clean run of three attempted here: the other two (same command, same case) got an "Approve" or "Changes" split — two of three review-true runs had the reviewer send back `Changes` on round 1 over a design question outside the task's stated checks (`max_cost_usd` is read by `main.rs`'s validation but never used by `run.rs`'s retry loop to actually stop a run early), and both of those then failed with an unrelated agent CLI error ("No conversation found with session ID") when attempt 2 tried to resume the implementer's session — an environment/session-resume issue in this sandbox, not a reviewer or harn bug, that stopped those two runs short of a final verdict. The third attempt's implementer produced a diff the reviewer approved outright on the same question. So on the one axis this case was built to test (the planted negative-value gap), review added cost (+30% tokens, +37% cost here) without catching anything, because the gap never actually occurred; on a different axis (an unused config field), the reviewer was inconsistent across attempts, sometimes blocking and sometimes approving the same kind of diff. This suggests `max-cost-flag`'s planted gap is not reliably hard enough to force a first-attempt miss — a better future case would need to use a harder-to-notice inference (e.g. referencing a check in a sibling file further from the one the agent is told to edit) to actually produce a comparison where review catches something review-off misses.

## Memory on/off pair (`memory-test-naming`)

A case with a `memory = [...]` list is run twice by `harn eval`: once as `name` with those lessons written to the project's `.harn/memory.md` (with `memory::add`) before the run, and once as `name (no memory)` with an empty memory. The previous memory file is put back afterwards. `memory-test-naming` has a trap: its task never states the `t_` test-naming convention that its last check enforces, only the seeded lesson does. Read the pair as: the `name` row passing while `name (no memory)` fails means the recorded lesson avoided a mistake that otherwise repeats. A failing `(no memory)` row does not make the suite exit non-zero. No numbers are recorded here yet: the real-agent pair has not been run.

## 2026-12-15 · re-run on current main (blocked, no numbers)

harn `615808b`. Intended settings: `harn eval --review false` on the six cases `max-attempts-flag`, `base-option`, `run-dry-run`, `eval-list`, `max-cost-flag`, `quiet-flag`, with the repo's `harn.toml` unchanged (`model = "sonnet"`, `max_attempts = 3`, `permission_mode = "auto"`, `sandbox = true`, approver as configured there), to compare with the 2026-12-01 "fmt as an automatic fix" run (66 turns, 3,257,158 tokens, $1.6578).

The run did not happen. All three base commits exist (`05061bf`, `668cc20`, `b505799` all resolve with `git cat-file -t`) and `cargo build` succeeded. The first case then failed at setup, before any agent call:

```
git worktree add -q -b harn/add-a-max-attempts-n-flag-to-harn-run-that-overr .harn/worktrees/add-a-max-attempts-n-flag-to-harn-run-that-overr 05061bf...
fatal: could not create directory of '.../harnaissance/.git/worktrees/add-a-max-attempts-n-flag-to-harn-run-that-overr': Operation not permitted
```

Cause: the environment this was attempted in (a sandboxed agent session) makes the repository's `.git/worktrees` read-only, so `harn eval` cannot create the per-case worktrees. This is an environment limit, not a problem with the cases or with harn. No case ran, so there are no turns, tokens, cost or comparison to report, and the `--review true` run was not attempted either. `evals/suite.toml` is unchanged.

To produce the numbers, run from a normal terminal (not a sandboxed session) at the repo root:

```
cargo build
cargo run -q -- eval --review false --case max-attempts-flag --case base-option --case run-dry-run --case eval-list --case max-cost-flag --case quiet-flag
```

## 2026-12-15 · first route comparison (blocked, no numbers)

harn `6eb3855`. Intended settings: the repo's `harn.toml` unchanged, `--review false`, one run per cell, on five cases that span kinds: `max-attempts-flag` (small single-file edit), `eval-list` (small, two files), `run-dry-run` (two files plus proof checks), `base-option` (multi-file, with tests and README), `memory-test-naming` (tiny edit with a convention trap). Routes: every profile `harn` offers for the project (`harn eval --list` is not needed; the names are the agent profiles in `harn.toml` and the built-in ones from `config::builtin_profile`).

The run did not happen. `harn eval --route` creates one git worktree per case and route, and the sandboxed session this was attempted in makes the repository's `.git/worktrees` read-only:

```
git worktree add -q -b probe-route-test $TMPDIR/probe-wt HEAD
fatal: could not create directory of '.../harnaissance/.git/worktrees/probe-wt': Operation not permitted
```

This is an environment limit, not a problem with the cases, the `--route` option or harn. No case ran, so there are no statuses, attempts, review rounds, tokens, cost or times to report, and none are invented here.

Suggested default route per card kind: none yet; there is no data.

Defaults unchanged: the default route set in the code stays as it is, because without numbers nothing supports a different one.

To produce the numbers, run from a normal terminal (not a sandboxed session) at the repo root, once per route name `<a>`, `<b>`, ... you want to compare (the `--route` flag is repeatable):

```
cargo build
cargo run -q -- eval --review false --route <a> --route <b> --case max-attempts-flag --case eval-list --case run-dry-run --case base-option --case memory-test-naming
```

Then add a table (route, status, attempts, review rounds, tokens, cost, time) per case, read it with the one-run-per-cell noise caveat, and change the defaults only if a cheaper route passes on the first attempt for a card kind.

## 2026-12-15 · retrieval on vs off on a large repository (case added, no numbers yet)

harn `77e2d9a` plus this change. Two cases were added to `evals/suite.toml`, `large-repo-retrieval-on` and `large-repo-retrieval-off`. They are identical except for `retrieval = true|false`, which overrides `[retrieval].enabled` for the case. The fixture is `evals/gen-large-repo.sh`, a deterministic script that writes 400 small Python modules (`shop/mod_NNNN.py`, ten vocabularies, every 40th also mentioning tax) plus one module, `shop/mod_0237_receipt.py`, with `receipt_total`. The task describes it only in words ("the total printed at the bottom of a customer's receipt is one cent too low, tax is cut off instead of rounded half up") and gives no path. The fixture's own test finds the function by name across the package, so the test does not reveal the path either. `harn eval` runs a `fixture` case in a fresh git repo under `.harn/fixtures/`, so each run starts from identical bytes. The untouched fixture fails its check (the half-cent test), so an agent that changes nothing cannot pass.

Command (from a normal terminal; repeat for more runs, mind `max_cost_usd = 6` per card in `harn.toml`):

```
cargo build
cargo run -q -- eval --review false --case large-repo-retrieval-on --case large-repo-retrieval-off
```

| mode | runs | pass rate | turns | tokens | cost (USD) |
|---|---|---|---|---|---|
| retrieval on | not run | – | – | – | – |
| retrieval off | not run | – | – | – | – |

Conclusion: none yet. The real-agent runs were not made in this session (they spend money on the real `claude` agent and the session was not set up for that), so there are no turns, tokens, cost or pass rates to compare, and none are invented here. Whether retrieval helps on a large repository is still unmeasured. Fill in the table from the `.harn/evals/*.jsonl` result lines (and the run logs under `.harn/fixtures/*/.harn/runs/` for turn counts), with several runs per mode, and state the result as it is, including if retrieval did not help.
