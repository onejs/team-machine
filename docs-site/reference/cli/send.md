---
title: "tm send"
description: "Send text into a live session (labelled as a send event) [aliases: msg]"
order: 14
---

```text
Send text into a live session (labelled as a send event)

Usage: tm send [OPTIONS] [SESSION_OR_TEXT]...

Arguments:
  [SESSION_OR_TEXT]...  Session id or slug followed by message text. With --children, pass only message text or use -m

Options:
      --children [<SESSION>]  Send to the live children of SESSION (default: this session)
      --subtree               With --children, reach every live descendant
      --machine <MACHINE_ID>  Require the session to belong to this federated machine
      --no-enter              Type the text without pressing Enter
      --priority              Skip the mail throttle and leave the current turn running
      --urgent                Mark urgent; verified human sends can interrupt the current turn
      --wake-cold             Deliver even when the target has been idle over an hour and its prompt cache is cold
  -m, --message <MESSAGE>     Message text
      --stdin                 Read the message body from stdin (useful for heredocs and multiline messages)
      --attach <PATH>         Attach an image file, stored on the machine that owns the target session (repeatable)
      --unverified            Send without human verification (marks the message as an unverified shell)
      --service <NAME>        Send sessionless tool output as a named service registered by the local daemon
  -h, --help                  Print help
```
