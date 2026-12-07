# Local daemon token

The iOS Swift binding reads launch credentials during connection configuration
hydration. The app attaches the local bearer only to loopback daemon URLs and
attaches the launch pairing bearer only to the pairing's origin.

A simulator can launch with `TM_DAEMON_TOKEN` or point `TM_HOME` at a directory
containing `serve-token`. A launch pairing uses `TM_PAIRED_DAEMON_URL` and
`TM_PAIRED_DAEMON_TOKEN`. The packaged Mac app reads its own launch credentials
from the daemon state directory.
