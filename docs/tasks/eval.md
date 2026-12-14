Add a `harn eval` subcommand that replays a versioned suite of tasks and reports attempts, tokens and cost per case, so changes to harn can be measured.

Suite file, default `evals/suite.toml` (override with `--suite <PATH>`):

```toml
[[case]]
name = "max-attempts-flag"        # unique, used in output
base = "05061bf"                  # revision the case starts from (passed as base to run::run)
task = "Add a --max-attempts ..."  # the task text
# checks = ["cargo test"]          # optional; overrides harn.toml checks for this case
```

Behavior:
- Put the logic in a new module crates/harn/src/eval.rs (suite parsing with serde + toml, deny unknown fields, error on duplicate names or an empty suite) and wire the CLI in crates/harn/src/main.rs. Reuse `run::run` from crates/harn/src/run.rs for each case, passing the case's base and a config whose checks are overridden when the case sets them. `--max-attempts` works here too.
- `--case <NAME>` (repeatable) runs only those cases; an unknown name is an error.
- After each case, remove its worktree and delete its branch (add `remove_worktree` to crates/harn/src/git.rs: `git worktree remove --force` then `git branch -D`), unless `--keep` is passed.
- Write one JSON line per case to `.harn/evals/<unix-ms>.jsonl` (reuse `RunLog`-style writing from crates/harn/src/runlog.rs or share its helper): name, base, status, attempts, usage, cost_usd, duration_ms, and the path of the case's run log.
- At the end print a table: one row per case (name, status, attempts, total tokens, cost) and a total row (passed/total, tokens, cost). Exit 1 if any case did not pass.
- A case where the agent fails or checks fail is recorded and the eval continues with the next case; only setup errors (bad suite, unknown base) abort.

Tests: unit tests in eval.rs for parsing (valid suite, unknown key, duplicate name, empty suite) and for the case filter; an end-to-end test in crates/harn/tests/ using the same fake-agent pattern as crates/harn/tests/run_fake_agent.rs, with a two-case suite (one passes, one fails its checks), asserting the results file, the exit code, and that the worktrees and branches were cleaned up.

Also create `evals/suite.toml` with the single case above: name `max-attempts-flag`, base `05061bf`, task exactly: "Add a --max-attempts <N> flag to `harn run` that overrides max_attempts from harn.toml (must be at least 1). Edit crates/harn/src/main.rs and add a test." Document `harn eval` briefly in README.md.
