---
title: Inbox and shares
description: Asynchronous questions, visual reviews, interactive markdown approvals, and durable server-stored answers across your phone, desktop and CLI.
order: 6
---

Agents' questions, previews and status updates go to one inbox, synced across the CLI and the web, macOS and iOS apps.

## Blocking and non-blocking questions

When an agent needs a decision from you, it posts a question to your inbox:

```sh
tm session inbox ask "Which account should this use?" --option "work" --option "personal"
tm share ./before-after --question "Ready to merge to main?" --option "Approve" --option "Tweak" --no-wait
```

- `--option` adds a one-tap choice in the apps.
- `tm session inbox ask` and `tm share --question` wait for your answer. With `--no-wait` the agent keeps working, and your answer arrives in its mailbox when you tap or reply.
- Answers are stored. If a command's output was cut off or an old inbox row has aged out, fetch the full question and answer from any machine by question ID (`i-...`) or share ID (`share-...`):

```sh
tm share show <question-id-or-share-id>
tm session inbox show <item-id>
```

Answer from the iOS, macOS or web app, or straight from a terminal:

```sh
tm session inbox list --unread
tm session inbox answer <item-id> --option-index 0
tm session inbox answer <item-id> "use the work account"
```

If an agent stopped at an in-terminal menu rather than posting an inbox question, use `tm session answer <session>` instead.

## Shares: replies, screenshots, folders, live ports and interactive cards

An agent that runs `tm share` with no arguments just before its final reply gets that reply posted to your inbox when the turn ends.

To share something right away, pass a file, screenshot folder, video, URL or localhost port:

```sh
tm share 3000
tm share ./report.html --title "Perf report"
tm share ./captures --question "Does this layout look right?" --option "Approve" --option "Adjust" --no-wait
tm share list
tm share open <share-id>
```

- Shared files stay on the machine that shared them until you open the share.
- Markdown files and shared replies can include one-tap pickers, checkboxes, live task, session and machine cards, metric grids, charts, flow diagrams and code diffs. Structured answers (`answer_data`) are checked against the shared file's SHA-256 digest and stored with the text reply.

```markdown
<MetricGrid columns={2}>
  <Metric label="Cold start" value="14 ms" delta="-78%" tone="positive" />
  <Metric label="Failures" value="0" />
</MetricGrid>

<YesNo id="ship" prompt="Ship it?" yes="Ship" no="Wait" />
```

Interactive blocks render inside shared `.md` files and shared replies. Inside a `-m` caption on an image or folder share they appear as plain text.

## Updates and reading what arrived

```sh
tm session inbox update --title "Auth fix" --body "Landed the redirect fix." --key auth-fix
tm session inbox digest          # one line per thread
tm session inbox show <item-id>
tm session inbox read <item-id>
tm session inbox mute <thread>
```

- `--key <key>` replaces the earlier update with the same key instead of adding another.
- Items group into threads, one per session by default. Muting a thread stops its badge count and keeps its history.
- `tm app alert` pings connected apps directly (add `--strong` for a system notification).
