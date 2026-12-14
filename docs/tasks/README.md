# Early task texts

These files are the task text originally given to `harn run` to bootstrap harn itself: `eval.md` produced `crates/harn/src/eval.rs`, `index.md` and `index-md.md` produced `crates/harn/src/index.rs` and the repository map it feeds into the context pack, and `tool-log.md` produced the tool/turn recording in `crates/harn/src/agent.rs`.

They used to live, uncommitted, in `.harn/tasks/` — the same directory that holds worktrees, board state and run logs and is excluded from git. Moving them here keeps this early history reviewable and versioned.

For work created after the board existed, a card's spec and chat history (`board.rs::ChatEntry`) are the normal record; no new files should be added here.
