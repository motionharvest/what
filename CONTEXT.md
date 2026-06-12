# CONTEXT

## Glossary

- **Task**: A unit of work represented as one Markdown file in `.tasks/`.
- **Task ID**: A 6-character lowercase hexadecimal identifier (for example `a3f9c1`) that uniquely identifies a Task.
- **Task Entry**: The top-half UI area used to create new Tasks.
- **Kanban**: The bottom-half UI area showing Tasks grouped by status.
- **Status**: The workflow state of a Task. Allowed values are `backlog`, `in_progress`, `stopped`, and `done`.
- **Dependency**: A relation where one Task requires one or more other Tasks to be `done` before it can move to `in_progress`.
- **Claim**: Moving a Task into `in_progress`.
- **Dependency Block**: The condition where a Task cannot be moved to `in_progress` because one or more dependencies are not `done`.
- **Needs Attention**: A persisted flag on a dependent Task indicating a dependency completed and the Task should be visibly highlighted until acknowledged by click.
- **Acknowledge**: User click action that clears a Task's `Needs Attention` indication.
