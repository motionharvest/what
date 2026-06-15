# CONTEXT

## Glossary

- **Task**: A unit of work represented as one Markdown file in `.what/`.
- **Task ID**: A 6-character lowercase hexadecimal identifier (for example `a3f9c1`) that uniquely identifies a Task.
- **Task Entry**: The top-half UI area used to create new Tasks.
- **List**: A named partition of Tasks. Each Task belongs to exactly one List.
- **Active List**: The List currently selected in the list tab row; scopes the Kanban board and new task creation.
- **List Registry**: The file that defines available Lists (`slug` plus display name), stored at `.what/.lists`.
- **Default List**: **Inbox** — used when a Task's `list:` is missing or unknown.
- **Kanban**: The bottom-half UI area showing Tasks filtered by Active List and active status tab.
- **Status**: The workflow state of a Task. Allowed values are `backlog`, `ready`, `in_progress`, `stopped`, and `done`.
- **Dependency**: A relation where one Task requires one or more other Tasks to be `done` before it can move to `in_progress`. Dependencies must stay within the same List.
- **Claim**: Moving a Task into `in_progress`.
- **Dependency Block**: The condition where a Task cannot be moved to `in_progress` because one or more dependencies are not `done`.
- **Needs Attention**: A persisted flag on a dependent Task indicating a dependency completed and the Task should be visibly highlighted until acknowledged by click.
- **Acknowledge**: User click action that clears a Task's `Needs Attention` indication.
- **Label**: A triage tag on a Task (`labels:` in frontmatter). Agent slices commonly use `ready-for-agent` or `needs-human`.
- **Parent**: Optional link to a parent Task (`parent:` in frontmatter). Child tasks can be listed with `what children <id>`.
- **Comment**: Append-only notes on a Task, stored in `.what/<id>.comments.jsonl` (not in the task markdown body).
