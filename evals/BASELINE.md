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
| review off | max-cost-flag | _pending_ | | | | |
| review on | max-cost-flag | _pending_ | | | | |

Read: this comparison needs two real `harn eval` runs (each one shells out to the `claude` CLI and costs real usage); the environment this change was written in has no `cargo` on `PATH` for the process that runs checks or the agent CLI, so those two runs could not be executed from here. The table above is the shape the comparison takes; run the two commands and fill it in to see whether the reviewer actually catches the missing negative-value check on the first attempt, and whether the extra reviewer cost is worth it.
