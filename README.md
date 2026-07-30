# what

A terminal kanban board and CLI for markdown tasks. Tasks are plain files in `.what/` — readable by you, greppable by your tools, and scriptable by coding agents.

No database, no server, no account. Just markdown in your repo.

```
┌─ Task: ───────────────────────────────────────────┐
│ Add dependency graph view                         │
└───────────────────────────────────────────────────┘
  Inbox   Design   Infra

  backlog | ready | in progress | stopped | done
  ─────────────────────────────────────────────────
  a3f9c1  Wire up notify debounce
  7b204e  Ship the CLI reference          !
  c0c9a3  Colors pass on list dividers
```

## Why

Task trackers live somewhere else. This one lives next to the code, in the same commit, in the same diff. That means:

- **Agents can read and write it.** `what ready --json` gives a coding agent its next unit of work; `what claim` takes it.
- **History is free.** Task changes show up in `git log` alongside the code that resolved them.
- **Nothing to sync.** The files are the state.

## Install

### Prebuilt binary

Download the archive for your platform from the [latest release](https://github.com/motionharvest/what/releases/latest), unpack it, and put `what` somewhere on your `PATH`:

```bash
tar xzf what-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
sudo install what-v0.1.0-x86_64-unknown-linux-gnu/what /usr/local/bin/
```

Builds are published for Linux (x86_64, glibc and static musl), macOS (Intel and Apple Silicon), and Windows (x86_64). Each release includes a `SHA256SUMS` file:

```bash
sha256sum --check --ignore-missing SHA256SUMS
```

On macOS, Gatekeeper will quarantine the unsigned binary — clear it with `xattr -d com.apple.quarantine what`.

### From source

Requires [Rust](https://rustup.rs/).

```bash
cargo install --git https://github.com/motionharvest/what.git
```

Or from a clone:

```bash
git clone https://github.com/motionharvest/what.git
cd what
cargo install --path .
```

Then, in any project:

```bash
what add "First task"
what              # open the board
```

Tasks are created under `.what/` in the current directory. Add `.what/` to that project's `.gitignore` if you'd rather keep them local.

## CLI

```bash
what add <title...>          # create a task
what list                    # list tasks grouped by status
what show <id>               # print full task markdown
what move <id> <status>      # change status
what update <id> [flags]     # update fields without an editor
what ready                   # list claimable ready tasks
what claim <id>              # move a ready, unblocked task to in_progress
what deps add <id> <blocker> # declare a dependency
what comment <id> <text>     # append a comment
```

`what help` is the source of truth for the full flag list.

Statuses are `backlog`, `ready`, `in_progress`, `stopped`, `done`. IDs are 6-character hex, assigned automatically.

## Agent workflow

`--json` and `--silent` make the CLI scriptable, so an agent can pull its own work:

```bash
# break a parent task into slices
id=$(what add "Slice title" \
  --body-file slice.md \
  --status ready \
  --label ready-for-agent \
  --parent <parent_id> \
  --silent)

what deps add "$id" <blocker_id>

# later, from the agent
what ready --json --label ready-for-agent
what claim "$id"
```

A task is claimable when its status is `ready` and every task in its `depends_on` list is `done`. Attempting to claim a blocked task fails rather than silently proceeding.

## Board

Three focus levels, shown in the status bar:

| Level | Enter from | Keys |
|-------|-----------|------|
| **Entry** | default | type to create a task; <kbd>↓</kbd> on empty input → Lists |
| **Lists** | <kbd>↓</kbd> from Entry | <kbd>tab</kbd>/<kbd>←</kbd>/<kbd>→</kbd> switch list; <kbd>n</kbd> new, <kbd>r</kbd> rename, <kbd>d</kbd> delete; <kbd>↓</kbd> → Status; <kbd>esc</kbd> → Entry |
| **Status** | <kbd>↓</kbd> from Lists | <kbd>tab</kbd>/<kbd>←</kbd>/<kbd>→</kbd> switch tab; <kbd>↑</kbd>/<kbd>↓</kbd> move focus; <kbd>esc</kbd> → Lists |

On a focused task: <kbd>a</kbd> action mode, <kbd>v</kbd> details, <kbd>Enter</kbd> edit in `$EDITOR`, <kbd>Delete</kbd> delete, <kbd>F2</kbd> structured entry form. In action mode, <kbd>←</kbd>/<kbd>→</kbd> step status, <kbd>↑</kbd>/<kbd>↓</kbd> reorder, <kbd>b</kbd>/<kbd>r</kbd>/<kbd>i</kbd>/<kbd>s</kbd>/<kbd>d</kbd> jump directly to a status.

Lists are managed from the board too. Click the `+` left of the list tabs (or press <kbd>n</kbd>) to create one; <kbd>r</kbd> renames the active list, keeping its slug; <kbd>d</kbd> deletes it, and when it still holds tasks the confirmation picks a list to move them to with <kbd>←</kbd>/<kbd>→</kbd>. The default Inbox and the last remaining list cannot be deleted.

The board scrolls with the mouse wheel as well as the arrow keys.

Tasks whose dependencies just completed are flagged with `!` until you click to acknowledge. Edits made by the CLI while the board is open refresh automatically — the board watches `.what/`.

## Storage

| Path | Contents |
|------|----------|
| `.what/<id>.md` | One task: YAML frontmatter + markdown body |
| `.what/.lists` | List registry, `slug DisplayName` per line |
| `.what/<id>.comments.jsonl` | Append-only comments |
| `.what.json` | Optional TUI config, e.g. `{"prompt":"Task:"}` |

A task file:

```markdown
---
id: a3f9c1
title: Wire up notify debounce
status: ready
list: default
depends_on: [7b204e]
labels: [ready-for-agent]
---

Body goes here.
```

Lists partition tasks; each task belongs to exactly one, defaulting to **Inbox**. Dependencies must stay within a list.

## Development

```bash
cargo build
cargo test
cargo run -- <command>   # run the CLI without installing
```

| Module | Role |
|--------|------|
| `src/main.rs` | TUI (`ratatui` + `crossterm`), focus, scroll, filesystem watch |
| `src/cli.rs` | CLI parsing and output |
| `src/tasks.rs` | Load/save, deps, labels, comments, status transitions |

Domain vocabulary is defined in [CONTEXT.md](CONTEXT.md). Agent-facing conventions are in [AGENTS.md](AGENTS.md).

### Releasing

Bump `version` in `Cargo.toml`, refresh the lockfile, then tag:

```bash
cargo build            # updates Cargo.lock
git commit -am "Release v0.2.0"
git tag v0.2.0
git push origin main --tags
```

Pushing the tag runs [`.github/workflows/release.yml`](.github/workflows/release.yml), which verifies the tag matches `Cargo.toml`, runs the tests, builds all five targets, and publishes a GitHub release with the archives, a `SHA256SUMS` file, and generated notes. The tag must be `v` + the exact crate version or the build fails before compiling anything.

## License

MIT — see [LICENSE](LICENSE).
