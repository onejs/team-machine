---
title: "tm share"
description: "Share a reply, text, a file, a folder, or a link"
order: 17
---

```text
Run tm share during a conversation turn to send its final reply when the turn ends.

Pass --message, a URL, file, folder, or localhost port to share immediately. Add --question to ask for a decision with or without an attachment.

Withdraw a shared question with tm session inbox withdraw <ITEM_ID> <REASON>.

Usage: tm share [OPTIONS] [URL|FILE|FOLDER|PORT] [COMMAND]

Commands:
  get   Download a share into the library without opening it
  list  List recent shares across the fleet
  open  Open the share folder in Finder, or one share by id
  show  Show one share (defaults to the most recent)
  help  Print this message or the help of the given subcommand(s)

Arguments:
  [URL|FILE|FOLDER|PORT]
          URL, file path, folder path, or localhost port to share immediately

Options:
      --session <SESSION>
          Session to attach the share to (default: $TM_SESSION)

      --title <TITLE>
          Title shown in the app

  -m, --message <TEXT>
          Markdown to share now, or a caption when sharing an attachment

      --question <QUESTION>
          Ask for a decision with this share

      --option <LABEL>
          Offer a one-tap answer (repeatable)

      --thread <THREAD>
          Group the question under this thread

      --timeout <SECONDS>
          Stop waiting after this long (0 waits indefinitely)

          [default: 0]

      --no-wait
          Post the question without waiting for an answer

      --json
          Emit the created share as JSON

      --watch
          Watch for new shares and open each with the native opener (no UI)

  -h, --help
          Print help (see a summary with '-h')
```

## tm share get

```text
Download a share into the library without opening it

Usage: tm share get <SHARE_ID>

Arguments:
  <SHARE_ID>

Options:
  -h, --help  Print help
```

## tm share list

```text
List recent shares across the fleet

Usage: tm share list [OPTIONS]

Options:
      --limit <LIMIT>  Maximum number of shares to print [default: 20]
      --json           Emit shares as JSON
  -h, --help           Print help
```

## tm share open

```text
With no id, rebuild the local share folder (links to captured files, weblocs for URLs) and open it. File bodies from other machines are not downloaded until you open a specific share. With an id, open that share, fetching a remote file first if needed.

Usage: tm share open [SHARE_ID]

Arguments:
  [SHARE_ID]


Options:
  -h, --help
          Print help (see a summary with '-h')
```

## tm share show

```text
Show one share (defaults to the most recent)

Usage: tm share show [OPTIONS] [SHARE_ID]

Arguments:
  [SHARE_ID]

Options:
      --json  Emit the share as JSON
  -h, --help  Print help
```
