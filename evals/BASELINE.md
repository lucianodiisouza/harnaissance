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
