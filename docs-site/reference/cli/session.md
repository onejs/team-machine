---
title: "tm session"
description: "Manage a session (resume, respawn, pause, handoff, rename, inbox)"
order: 15
---

```text
Inspect or control a session. With no subcommand, prints the current session identity and machine (--json for JSON).

Use `tm session respawn <session> --resume --machine <host>` to move an idle detached agent to another machine.

Usage: tm session [OPTIONS]
       tm session <COMMAND>

Commands:
  answer     Answer a session's question (labelled as an answer event) [aliases: reply]
  command    Run a slash command in a live session (labelled as a command event) [aliases: cmd, slash]
  continue   Resume one session, a scope, or all live agents [aliases: cont]
  handoff    Hand off a session's summary + recent activity to another agent
  inbox      Read the inbox: what agents have sent you
  input      Low-level raw input into a session's terminal (key | type | bytes)
  interrupt  Interrupt one session, a scope, or all live agents
  parent     Set a session's parent in the session tree, or --root to detach it
  pause      Pause a session or agent: nothing automated reaches it until `tm session pause --off`
  rename     Rename and pin a session's human-friendly slug
  respawn    Restart a detached/headless agent from fresh context, or keep its native thread with --resume
  resume     Find a session by description and resume it (attach if live, else relaunch)
  shell      Switch this session's shell to a configured target or local
  wake       Wake a sleeping session now, or after a delay
  help       Print this message or the help of the given subcommand(s)

Options:
      --json
          Output identity as JSON

  -h, --help
          Print help (see a summary with '-h')
```

## tm session answer

```text
Answer a session's question (labelled as an answer event)

Usage: tm session answer [OPTIONS] <SESSION> [TEXT]...

Arguments:
  <SESSION>  Session id (or `latest`)
  [TEXT]...

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --no-enter              Type the text without pressing Enter
      --option-index <INDEX>  Answer with the pending question option at this zero-based index
      --option-label <LABEL>  Answer with the pending question option whose label matches exactly
      --wake-cold             Deliver even when the target has been idle over an hour and its prompt cache is cold
  -h, --help                  Print help
```

## tm session command

```text
Run a slash command in a live session (labelled as a command event)

Usage: tm session command [OPTIONS] <SESSION> <SLASH_COMMAND>...

Arguments:
  <SESSION>           Session id (or `latest`)
  <SLASH_COMMAND>...  Slash command text, beginning with `/`

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --no-enter              Type the slash command without pressing Enter
      --wake-cold             Deliver even when the target has been idle over an hour and its prompt cache is cold
  -h, --help                  Print help
```

## tm session continue

```text
Resume one session, a scope, or all live agents

Usage: tm session continue [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Session id or alias to resume

Options:
      --machine <MACHINE_ID>  Require the session target to belong to this federated machine
      --scope <SCOPE>         Resume every live agent in a scope
      --all                   Resume every live agent on this machine
      --text <TEXT>           Resume text (default: continue)
  -h, --help                  Print help
```

## tm session handoff

```text
Hand off a session's summary + recent activity to another agent

Usage: tm session handoff [OPTIONS] [TO]

Arguments:
  [TO]  Recipient session id or alias that should resume the work (omit with --native)

Options:
      --from <FROM>        Source session id (default: TM_SESSION when invoked by an agent)
  -m, --message <TEXT>     Extra context appended to the handoff prompt
      --lines <N>          How many denoised recent lines to include from the source PTY [default: 50]
      --full               Full fidelity: park the source's whole transcript in a durable file and point the recipient at it. With no recipient, also spawns the fresh session that receives it.
      --profile <PROFILE>  Profile for the session --full spawns (default: the source session's profile)
      --passive            Record the durable handoff only; don't inject as a prompt into the recipient
      --native             Spawn a fresh session that resumes the original provider session (claude --resume or codex resume) and restores its uncommitted work, with the summary as the first message. Needs no recipient.
      --stop-source        Stop the source session after the handoff is delivered (cascades to its sub-agents). Skipped when the handoff could not be delivered.
      --wake-cold          Deliver even when the recipient has been idle over an hour and its prompt cache is cold
  -h, --help               Print help
```

## tm session inbox

```text
Read the inbox: what agents have sent you

Usage: tm session inbox [COMMAND]

Commands:
  answer    Answer a question item, unblocking the agent that asked
  digest    One rolled-up line per thread: what arrived while you were gone
  list      List inbox threads and their items
  mute      Mute a thread so it stops raising the badge
  read      Mark an item read
  show      Show one item in full; a person running it marks it read
  throttle  Coalesce automated messages into one delivery per window
  wait      Wait for an answer to a question shared with --no-wait
  withdraw  Withdraw your own open question, settling it with a reason and no answer
  help      Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm session inbox answer

```text
Answer a question item, unblocking the agent that asked

Usage: tm session inbox answer [OPTIONS] <ITEM_ID> [TEXT]...

Arguments:
  <ITEM_ID>
  [TEXT]...  Free-text answer

Options:
      --option-index <INDEX>  Answer with the offered option at this zero-based index
  -h, --help                  Print help
```

## tm session inbox digest

```text
One rolled-up line per thread: what arrived while you were gone

Usage: tm session inbox digest [OPTIONS]

Options:
      --unread  Only unread items
      --all     Every thread instead of the top threads (--json is always complete)
      --json    Emit digest rows as JSON
  -h, --help    Print help
```

## tm session inbox list

```text
List inbox threads and their items

Usage: tm session inbox list [OPTIONS]

Options:
      --unread           Only unread items
      --kind <KIND>      share | update | question | alert
      --thread <THREAD>  Only this thread
      --all              Every thread and item instead of the top threads with their newest items (--json is always complete)
      --json             Emit threads as JSON
  -h, --help             Print help
```

## tm session inbox mute

```text
Mute a thread so it stops raising the badge

Usage: tm session inbox mute [OPTIONS] <THREAD>

Arguments:
  <THREAD>

Options:
      --unmute  Unmute instead
  -h, --help    Print help
```

## tm session inbox read

```text
Mark an item read

Usage: tm session inbox read [OPTIONS] <ITEM_ID>

Arguments:
  <ITEM_ID>

Options:
      --unread  Mark it unread instead
  -h, --help    Print help
```

## tm session inbox show

```text
Show one item in full; a person running it marks it read

Usage: tm session inbox show [OPTIONS] <ITEM_ID>

Arguments:
  <ITEM_ID>

Options:
      --json  Emit the item as JSON
  -h, --help  Print help
```

## tm session inbox throttle

```text
An explicit interval starts a window with the first automated message. Agent messages, service wakes and unverified shell sends join the same window. Human messages arrive immediately.

Without an explicit setting, the profile or fleet policy controls delivery. Use --off to disable the throttle and release the queue.

With no flags, prints the current setting and what is queued.

Usage: tm session inbox throttle [OPTIONS] [SESSION]

Arguments:
  [SESSION]
          Session id, slug, or alias whose inbox to configure (default: $TM_SESSION)

Options:
      --interval <DURATION>
          Coalesce inbound agent messages into one delivery per window, e.g. `5m`

      --off
          Stop coalescing and release anything already queued

      --flush
          Deliver the queued window now. On your own session this pulls it into the current turn. On another session it releases the window at that session's next idle or errored moment.

      --json
          Emit the throttle state as JSON

  -h, --help
          Print help (see a summary with '-h')
```

## tm session inbox wait

```text
Wait for an answer to a question shared with --no-wait

Usage: tm session inbox wait [OPTIONS] <ITEM_ID>

Arguments:
  <ITEM_ID>

Options:
      --timeout <SECONDS>  Give up waiting after this long (0 waits indefinitely) [default: 0]
      --json               Emit the answered item as JSON
  -h, --help               Print help
```

## tm session inbox withdraw

```text
Withdraw an open question the asking session no longer needs answered, for example because the owner replied elsewhere. The row keeps its history, records the reason with no answer or chosen option, settles the reader's replica, and allows the session to ask another question.

Usage: tm session inbox withdraw <ITEM_ID> <REASON>...

Arguments:
  <ITEM_ID>


  <REASON>...
          Why it no longer needs an answer

Options:
  -h, --help
          Print help (see a summary with '-h')
```

## tm session input

```text
Low-level raw input into a session's terminal (key | type | bytes)

Usage: tm session input <COMMAND>

Commands:
  key   Send named key(s)/chord(s): enter, esc, tab, up, down, delete, ctrl-c, shift-tab, …
  type  Type literal text WITHOUT pressing Enter (raw keystrokes, not a logged message)
  help  Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```

## tm session input key

```text
Send one or more keys/chords into a session's terminal, in order.

NAMED KEYS
  enter (return, cr)   esc (escape)        tab        backtab (shift-tab)
  space                backspace (bs)      delete (del)   insert (ins)
  up down left right   home  end           pageup (pgup)  pagedown (pgdn)
  f1 .. f12            a single character (e.g. y, n, /, 5)

CHORDS (combine with -)
  ctrl-c  ctrl-d  ctrl-u  ctrl-k  ctrl-w  ctrl-a  ctrl-e  ctrl-l  ctrl-r
  alt-enter  alt-backspace  alt-f  alt-b
  ctrl-left  shift-tab  ctrl-shift-home   (modifiers fold into the sequence)

EXAMPLES
  tm session input key latest down down enter     # pick the 3rd menu item
  tm session input key latest ctrl-c              # interrupt
  tm session input key latest delete              # forward-delete a char
  tm session input type latest "gpt-5"            # filter a picker, no submit

Usage: tm session input key [OPTIONS] <SESSION> <KEY>...

Arguments:
  <SESSION>
          Session id (or `latest`)

  <KEY>...
          One or more keys, in order (e.g. down down enter)

Options:
      --machine <MACHINE_ID>
          Require the session to belong to this federated machine

  -h, --help
          Print help (see a summary with '-h')
```

## tm session input type

```text
Type literal text WITHOUT pressing Enter (raw keystrokes, not a logged message)

Usage: tm session input type [OPTIONS] <SESSION> <TEXT>...

Arguments:
  <SESSION>  Session id (or `latest`)
  <TEXT>...

Options:
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
  -h, --help                  Print help
```

## tm session interrupt

```text
Interrupt one session, a scope, or all live agents

Usage: tm session interrupt [OPTIONS] [SESSION]

Arguments:
  [SESSION]  Session id or alias to interrupt

Options:
      --machine <MACHINE_ID>  Require the session target to belong to this federated machine
      --scope <SCOPE>         Interrupt every live agent in a scope
      --all                   Interrupt every live agent on this machine
  -h, --help                  Print help
```

## tm session parent

```text
Set a session's parent in the session tree. The session keeps running on its current machine. The coordinator serializes parent changes so cycles cannot span machines. Pass --root to detach the session from its parent.

Usage: tm session parent [OPTIONS] <SESSION> [NEW_PARENT]

Arguments:
  <SESSION>
          Session id, slug, or alias to reparent

  [NEW_PARENT]
          New parent session id, slug, or alias

Options:
      --root
          Detach the session from its parent so it becomes a root

      --json
          Print the result as JSON

  -h, --help
          Print help (see a summary with '-h')
```

## tm session pause

```text
Pausing keeps the session alive and idle. Agent mail, urgent mail, finish notices, `tm wait` wakes, `tm session wake`, schedules and loop prompts are held durably; a person's own message still goes through. A relaunch or `tm profile start` stays paused. `--off` lifts the pause: five or fewer held messages are delivered as one batch, and more are offered in the app as attachments to send or clear.

Usage: tm session pause [OPTIONS] <SESSION>

Arguments:
  <SESSION>
          Session id, slug, alias, or agent id

Options:
      --off
          Lift the pause and deliver what it held

      --json
          Emit the result as JSON

  -h, --help
          Print help (see a summary with '-h')
```

## tm session rename

```text
Rename and pin a session's human-friendly slug

Usage: tm session rename <SESSION> <NEW_NAME>

Arguments:
  <SESSION>   Session id or existing slug
  <NEW_NAME>  New pinned session name

Options:
  -h, --help  Print help
```

## tm session respawn

```text
Restart a detached/headless agent from fresh context, or keep its native thread with --resume

Usage: tm session respawn [OPTIONS] <SESSION>

Arguments:
  <SESSION>  Detached/headless session id or alias to restart

Options:
      --tree                          Carry descendants to the target too
      --json                          Print the resume or move result as JSON
      --who <SELECTOR>                Try these groups or models with effort in order (repeat or comma-separate)
      --settle-request <REQUEST_ID>   Finish this confirmed respawn request on its owning machine: complete custody, commit the successor link and slug, and retire the predecessor. Launches nothing
      --confirm-model-change          Confirm a lower-tier or unranked replacement model
      --resume                        Keep the provider's conversation. Changing accounts for agy requires a fresh --handoff
      --idle                          Start idle. The brief and handoff stay pending, and the replacement starts no turn until its first send, which delivers them
      --profile <PROFILE>             Launch the replacement with this profile
      --runner <RUNNER>               Runner for the replacement
      --group <GROUP>                 Choose the replacement's runner from this group
      --effort <EFFORT>               Reasoning effort for the replacement (e.g. `low`, `medium`, `high`)
  -e, --effort-level <LEVEL>          General effort level
      --account <ACCOUNT>             Configured provider account for the replacement. With --resume, continue under that account when the provider supports it
      --account-strategy <STRATEGY>   Account routing strategy for the replacement
      --account-pool <A,B>            Account pool for the replacement's provider
      --permissions <SET>             Permission set for the replacement instead of the recorded one (e.g. `global:worker`); a caller may only delegate a set it holds
      --handoff <FILE>                Read this optional handoff file (under 4 KB) after the replacement's original brief
      --cwd <PATH>                    Workspace for the replacement. With --resume, this must be an active managed worktree of the same repository on the owning machine
      --machine <MACHINE>             Replace on another machine
      --worktree <TREE>               Create or reuse a managed worktree for the replacement
      --execution-target <TARGET>     Execution target for the replacement shell, or local
      --slug <SLUG>                   Name for the replacement session
      --task <TASK>                   Attach a task to the replacement
      --stop-first                    With --resume --cwd, stop a working session first and relocate it instead of refusing until it is idle; the replacement continues the cut turn in the new tree
      --quiet                         Print only the new session id
      --abandon-request <REQUEST_ID>  Launch nothing. Retire an unsettled respawn whose executor is gone. A live predecessor is allowed only when its staged successor has ended and holds no custody. The request is not continued
      --reason <TEXT>                 Why the request is abandoned, recorded on its receipt
  -h, --help                          Print help
```

## tm session resume

```text
Find a session by description and resume it (attach if live, else relaunch)

Usage: tm session resume [OPTIONS] [QUERY]...

Arguments:
  [QUERY]...  What the session was about, in plain words; defaults to the most recently closed session

Options:
      --summary            Confirm a fresh conversation from the saved summary, keeping the same Team Machine session
      --model <URI>        Matcher model (e.g. sidecar:pi/deepseek/deepseek-v4, api://anthropic/claude-haiku-4-5); defaults to resume.model
      --scope <NAME>       Narrow to one stored scope instead of the current Git project
      --all                Search every scope, not just the cwd's Git project
      --machine <MACHINE>  Find and relaunch the session on one federated machine
      --account <NAME>     Resume with one configured Claude/Codex account
      --json               Print ranked matches as JSON instead of resuming
  -h, --help               Print help
```

## tm session shell

```text
Switch this session's shell to a configured target or local

Usage: tm session shell <TARGET>

Arguments:
  <TARGET>

Options:
  -h, --help  Print help
```

## tm session wake

```text
Wake a sleeping session now, or after a delay

Usage: tm session wake [OPTIONS] --message <TEXT> <SESSION>

Arguments:
  <SESSION>  Session to wake

Options:
  -m, --message <TEXT>  What to tell the session on wake
      --in <DURATION>   Wake after this long instead of now (max 12h)
      --wake-cold       Deliver even when the target has been idle over an hour and its prompt cache is cold
      --json            Emit the result as JSON
  -h, --help            Print help
```
