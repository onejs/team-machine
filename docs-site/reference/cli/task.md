---
title: "tm task"
description: "Create, list, update, and staff tasks"
order: 20
---

```text
Create, track, link, and staff tasks in this project or the global lane.

Usage: tm task <COMMAND>

Commands:
  board         Read changes since you last read a lane's task board
  create        Create a durable task in this project
  inbox         Route incoming agent updates and finish notices to a lane task
  link          Attach session/commit provenance to a task
  list          List tasks in this project (and the global lane)
  local-import  Initialize the local task store from a snapshot or as a new board
  publish       Publish a task and confirm remote acceptance before sharing its id
  show          Show one task in full
  slots         Configure automatic staffing for a lane task
  unlink        Remove erroneous commit provenance from a task
  update        Update task(s) (status/title/body/assignees/claim)
  help          Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help (see a summary with '-h')
```

## tm task board

```text
Read changes since you last read a lane's task board

Usage: tm task board [OPTIONS] <LANE>

Arguments:
  <LANE>

Options:
      --json  Emit all unread changes as JSON
      --peek  Leave your last-read position unchanged
      --full  Show all unread changes and complete notes
  -h, --help  Print help
```

## tm task create

```text
Create a durable task in this project

Usage: tm task create [OPTIONS] <TITLE>

Arguments:
  <TITLE>  One-line imperative title

Options:
      --body <TEXT>              Markdown body / acceptance criteria
      --status <STATUS>          open|in_progress|blocked|done|canceled
      --assignee <ID>            Assignee slug for durable assignment, or a session id (repeatable, comma-separated)
      --label <LABEL>            Label(s) (repeatable, comma-separated)
      --priority <PRIORITY>      none|low|med|high|urgent or 0..4
      --placement <PLACEMENT>    Worker placement: fleet, machine, workspace, or a machine or group
      --parent <ID>              Task id to nest under
      --blocked-by <BLOCKED_BY>  Add prerequisite task ids from this task lane
      --global                   Write to the global lane (~/.team-machine/tasks) not this project; machine-local, use a project lane for cross-machine assignments
      --json                     Emit the created task as JSON
  -h, --help                     Print help
```

## tm task inbox

```text
Route incoming agent updates and finish notices to a lane task

Usage: tm task inbox [OPTIONS] [LANE|off|default]

Arguments:
  [LANE|off|default]

Options:
      --session <SESSION>  Local recipient (defaults to your session)
  -h, --help               Print help
```

## tm task link

```text
Attach session/commit provenance to a task

Usage: tm task link [OPTIONS] <ID>

Arguments:
  <ID>  Task id

Options:
      --session <SESSION>  Session id(s) to link; repeatable and comma-separated
      --commit <SHA>       Commit SHA or local revision (resolved before linking); repeatable and comma-separated
      --json               Emit the updated task as JSON
  -h, --help               Print help
```

## tm task list

```text
List tasks in this project (and the global lane)

Usage: tm task list [OPTIONS]

Options:
      --status <STATUS>          Filter by status
      --ready                    Only open tasks with no unfinished blockers
      --blocker <ID>             Tasks directly blocked by this task
      --parent <ID>              Tasks directly under this parent
      --assignee <SLUG|SESSION>  Filter by assignee slug or session id
      --all                      Include done/canceled tasks (hidden by default)
      --label <LABEL>            Require every given label
      --all-projects             Include configured projects and the global lane
      --global                   List only the global lane
  -n, --limit <N>                Show the N most recently updated tasks (0 for every task; default 30 in text, every task in --json)
      --json                     Emit as JSON (task bodies left out; `tm task show` reads one)
      --bodies                   Include each task's body in the JSON
      --field-marks              Include each task's field_marks in the JSON (left out by default: they are most of a listing's bytes)
  -h, --help                     Print help
```

## tm task local-import

```text
Initialize the local task store from a snapshot or as a new board

Usage: tm task local-import [OPTIONS] [SNAPSHOT]

Arguments:
  [SNAPSHOT]

Options:
      --empty
  -h, --help   Print help
```

## tm task publish

```text
Publish a task and confirm remote acceptance before sharing its id

Usage: tm task publish [OPTIONS] <ID>

Arguments:
  <ID>  Task id

Options:
      --json  Emit the publication receipt as JSON
  -h, --help  Print help
```

## tm task show

```text
Show one task in full

Usage: tm task show [OPTIONS] <ID>

Arguments:
  <ID>  Task id

Options:
      --json      Emit as JSON
      --all       Include all task notes
      --full      Print all notes and the body without shortening long lines
      --no-notes  Omit task notes
  -h, --help      Print help
```

## tm task slots

```text
Configure automatic staffing for a lane task

Usage: tm task slots [OPTIONS] [LANE]

Arguments:
  [LANE]  Lane task whose immediate children are series. Omit to list all slot rules

Options:
      --limit <LIMIT>
          Number of workers. Zero pauses new launches
      --remove
          Remove the saved rule
      --group <GROUP>
          Runner group for each worker
      --who <SELECTOR>
          Ordered launch selectors for each worker
  -e, --effort <EFFORT>
          General effort level for each worker (`light`, `standard`, `hard`, `max`), mapped per model
      --compact-at <TOKENS>
          Default compaction threshold in tokens. Use 0 or none to clear it
      --permissions <PERMISSIONS>
          Explicit permission set to delegate to each worker
      --tier-authority <TIER_AUTHORITY>
          Documented owner authority for a model tier when launch policy requires it
      --execution-target <EXECUTION_TARGET>
          Lane's default shell execution target, or local
      --placement <PLACEMENT>
          Default worker placement (fleet, machine, workspace, or a machine or group). A series inherits its nearest task setting first
      --staffing <STAFFING>
          Staff this lane with `rules/<name>.ts` instead of `rules/staffing.ts`
      --max <MAX>
          Upper bound on the staffing rule's limit
      --lead <LEAD>
          Lead's slug, session ID or qualified profile. Defaults to the calling agent
      --release-series <ID>
          Release one or more series for first staffing. With --preview, show the result without saving
      --preview
          Show which series the rule could launch without saving changes
  -h, --help
          Print help
```

## tm task unlink

```text
Remove erroneous commit provenance from a task

Usage: tm task unlink [OPTIONS] <ID>

Arguments:
  <ID>  Task id

Options:
      --commit <SHA>  Commit SHA(s) to remove (hex only, never resolved); repeatable and comma-separated
      --json          Emit the updated task as JSON
  -h, --help          Print help
```

## tm task update

```text
Update one or more tasks with the same patch. Claim one task at a time. A shared task store must confirm a claim before the command reports success. On Git-backed boards, ordinary edits are saved locally and queued for publication.

Usage: tm task update [OPTIONS] <ID>...

Arguments:
  <ID>...
          Task id(s); one patch applies to each, sharing one publication

Options:
      --title <TITLE>
          New title

      --status <STATUS>
          New status

      --owner-status <STATE:TEXT>
          Owner lane report, e.g. `working: implementing the fix` (working|blocked|needs|landed, one line); `working:` sets the `doing` line and `working:` with no text clears it

      --placement <PLACEMENT>
          Worker placement: fleet, machine, workspace, a machine or group, or inherit to clear

      --park <REASON>
          Park a series so slots cannot staff it

      --unpark
          Allow slots to staff this series again

      --body <TEXT>
          Replace the markdown body

      --append <TEXT>
          Append one paragraph to the markdown body; the agent holding the task sees exactly these lines at its next turn

      --note <TEXT>
          Add a note to the task log; the agent holding the task sees it as one line at its next turn

      --append-file <PATH>
          Append a UTF-8 file as one paragraph to the markdown body

      --priority <PRIORITY>
          none|low|med|high|urgent or 0..4

      --assignee <ID>
          Add assignee(s)

      --unassign <ID>
          Remove assignee(s)

      --label <LABEL>
          Add label(s)

      --remove-label <LABEL>
          Remove label(s); removal wins if also passed with --label

      --parent <ID>
          Set task id to nest under

      --blocked-by <BLOCKED_BY>
          Add prerequisite task ids from this task lane

      --remove-blocker <REMOVE_BLOCKERS>
          Remove prerequisite task ids

      --claim
          Claim the task for this session (open -> in_progress)

      --release
          Release any current claim (in_progress -> open)

      --session <SESSION>
          Acting session for --claim (default: $TM_SESSION)

      --json
          Emit the updated task as JSON

  -h, --help
          Print help (see a summary with '-h')
```
