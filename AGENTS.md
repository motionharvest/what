# backlog-task-create (`what`)

Terminal kanban task board + CLI for markdown tasks in `.what/`. Rust (`cargo build` → `target/debug/what`).

## Issue tracking

This repo uses **`what`**, not `bd`, for agent-ready work (to-issues / to-prd compatibility).

| Concept | `what` |
|--------|--------|
| Issue | Task (`.what/<id>.md`) |
| Issue ID | 6-char lowercase hex |
| Blocked by | `depends_on` (`what deps add`) |
| Ready for agents | `status: ready` + label `ready-for-agent` + deps done |
| HITL slice | label `needs-human` |
| Parent epic/PRD | `--parent <id>` or `## Parent` in body |
| Comments | `.what/<id>.comments.jsonl` (`what comment`) |

### Agent workflow (to-issues)

```bash
what show <parent_id> --with-comments

id=$(what add "Slice title" \
  --body-file slice.md \
  --status ready \
  --label ready-for-agent \
  --parent <parent_id> \
  --silent)

what deps add "$id" <blocker_id>   # if not passed via --deps at create
what ready --json --label ready-for-agent
what claim "$id"
```

Full command reference: **`what help`**

## Storage

- Tasks: `.what/<id>.md` (YAML frontmatter + markdown body)
- Lists registry: `.what/.lists` (`slug DisplayName` per line; default `default Inbox`)
- Comments: `.what/<id>.comments.jsonl`
- Optional TUI prompt override: `.what.json` (`{"prompt":"Task:"}`)

Domain glossary: **`CONTEXT.md`**

## Architecture

| Module | Role |
|--------|------|
| `src/main.rs` | TUI (`ratatui` + `crossterm`), focus/scroll, filesystem watch refresh |
| `src/cli.rs` | CLI parsing and output (`what help` is source of truth for flags) |
| `src/tasks.rs` | Task/list load/save, deps, labels, comments, status transitions |

External CLI edits while the TUI is open refresh via `notify` on `.what/` (debounced).

## Build and test

```bash
cargo build
cargo test
```

Run the board: `what` (no args). Run CLI: `what <command>` or `cargo run -- <command>`.

## TUI

Three focus levels (see status bar hints):

| Level | Enter from | Keys |
|-------|------------|------|
| **Entry** | default | type to create; ↓ (empty input) → Lists |
| **Lists** | ↓ from Entry | tab/←/→ switch list; `n` new, `r` rename, `d` delete; ↓ → Status; esc → Entry |
| **Status** | ↓ from Lists | tab/←/→ switch status tab; ↑/↓ move task focus; esc → Lists |

Task board behavior:

- Filtered by **active list** + **active status tab**
- **Scrollable** task list: ↑/↓ scroll one task at a time when the next/previous row is off screen; mouse wheel scrolls the viewport 3 lines per notch without moving focus; column header stays fixed
- Scroll resets when switching list or status tab
- Click a task → action mode; click again → external editor (`VISUAL` / `EDITOR`, else `micro` or `nano`)
- `a` action mode, `v` details modal, `Delete` delete task, `F2` structured entry form
- List lifecycle from the tab strip: click `+` (left of the tabs) or `n` to create, `r` to rename (slug is preserved), `d` to delete — delete confirms and, when the list holds tasks, picks a reassign target with ←/→; the default Inbox and the last list are protected
- Tasks with completed dependencies show `!` until clicked (acknowledge)

Action mode (focused task): ←/→ step status, ↑/↓ reorder within column, `b/r/i/s/d` jump status, Enter edit, Esc cancel.

## Conventions

- Task IDs are 6-char hex; never hand-assign
- Default list is **Inbox** when `list:` is missing or unknown
- Dependencies must stay within the same list; `in_progress` is blocked until deps are `done`
- Prefer `--json` / `--silent` in scripts; use `--body-file` for slice bodies
- Do not treat `.what/` as generated — tasks are the source of truth

## Pointers

- Full CLI: `what help`
- Domain terms: `CONTEXT.md`
