Record what the agent did in each run, so we can see where turns and tokens go: every tool call and the usage of every model turn, saved in the run log.

1. In crates/harn/src/agent.rs, replace the ad-hoc loop over stream-json lines with a small `Collector` that takes each parsed event (`fn push(&mut self, event: &serde_json::Value)`) and is unit-testable without a process. It keeps:
   - `tools`: one entry per `tool_use` block in `assistant` events: `{ turn, name, detail, is_error }`. `detail` is the same one-line summary the live feed shows (move that logic in crates/harn/src/feed.rs into a public function and reuse it, without the `→` prefix). `is_error` is set from the `tool_result` with the matching `tool_use_id` in a later `user` event.
   - `turns`: one entry per assistant message, deduplicated by `message.id` (stream-json can emit several events for the same message): `{ input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens }` from `message.usage`, plus how many tool calls that message made. `turn` in `tools` is the index into this list.
   - the final `result` event, as today.
2. Add `tools` and `turns` to `AgentResult` (serialized, never read from the result JSON), so the `attempt` events in the run log carry them with no other change to crates/harn/src/run.rs.
3. In the summary printed by `harn run` (`render` in crates/harn/src/run.rs), add one line with tool call counts by name across all attempts, most used first, e.g. `tools:    Bash 8, Read 5, Edit 4 (2 failed)`.

Tests: unit tests for `Collector` with a realistic sequence of events (two messages, one repeated message id, a tool_use and its failing tool_result, a final result); a test for the summary line; and extend crates/harn/tests/run_fake_agent.rs so the fake agent prints an assistant event with a `tool_use` before its result and the run log's attempt contains that tool call. Mention the new run log fields in README.md.
