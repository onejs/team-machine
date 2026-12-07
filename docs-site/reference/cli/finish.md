---
title: "tm finish"
description: "Finish a session: record its result, notify its parent once, free its simulators and browsers"
order: 7
---

```text
Finish a session: record its result, notify its parent once, free its simulators and browsers

Usage: tm finish [OPTIONS] [SESSION]

Arguments:
  [SESSION]
          Session id or alias (default: this session)

Options:
  -m, --message <TEXT>
          Final result text for the parent (required, or --handoff, when finishing yourself)

      --handoff <PATH>
          UTF-8 handoff file for the parent, at most 4096 bytes.

          Use a private directory, e.g. /tmp/$TM_SESSION/handoff.md. Nested private directories do not need a session id in their path.

          Files directly in /tmp, /var/tmp, the system temp directory, or a claude-* directory directly under those roots must include the finishing session id in the resolved path, e.g. /tmp/handoff-$TM_SESSION.md.

          Text with spaces that names no file is sent as the result, like -m.

      --grace <DURATION>
          Grace before the daemon closes the session, e.g. 5m (default 5m)

      --force
          Finish without checking for open child steps or taking your lane's next ready work

  -h, --help
          Print help (see a summary with '-h')
```
