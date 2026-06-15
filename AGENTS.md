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
- Lists registry: `.what/.lists`
- Comments: `.what/<id>.comments.jsonl`

Domain glossary: **`CONTEXT.md`**

## Build and test

```bash
cargo build
cargo test
```

## TUI

- Run `what` with no args for the interactive board
- External CLI edits refresh the open board via filesystem watch (`notify` on `.what/`)
