Add a hash index of the repository and a `harn index` subcommand that builds or updates it.

Index (new module crates/harn/src/index.rs):
- Files: the repo's tracked files plus untracked files that are not ignored (`git ls-files --cached --others --exclude-standard`), skipping anything under `.harn/`, binaries (a NUL byte in the first 8 KiB) and files over 1 MiB.
- Hash: the git blob id of the file's current contents. Take it from `git ls-files -s` for files whose working copy matches the index, and from `git hash-object` (batched with `--stdin-paths`) for modified or untracked files, so no new hashing crate is needed. Add these helpers to crates/harn/src/git.rs.
- Per file: path, hash, bytes, lines, and a list of symbols. Symbols come from simple line-based patterns per extension, no parser crates: Rust (`fn`, `struct`, `enum`, `trait`, `mod`, `impl`, `const`, `type`, with any `pub`/`pub(crate)`/`async` prefix), TypeScript/JavaScript (`function`, `class`, `interface`, `type`, `export const`), Python (`def`, `class`), Go (`func`, `type`). Each symbol records kind, name and line number. Other extensions get no symbols.
- Stored as JSON at `<repo root>/.harn/index.json`. Updating is incremental: a file whose hash is unchanged keeps its stored entry without being read again; changed or new files are re-read; deleted files are dropped.
- `harn index` updates the index for the repo containing the current directory and prints one line: files indexed, files re-read, symbols, and the index path.

Tests: unit tests in index.rs for symbol extraction in each language (including `pub(crate) async fn` and an indented method in an `impl`), for skipping binaries and `.harn/`, and for incremental updates (second run re-reads nothing; editing one file re-reads only that file; deleting a file drops it), using the temp repo helper in crates/harn/src/git.rs. Document `harn index` briefly in README.md. Do not change the context pack yet.
