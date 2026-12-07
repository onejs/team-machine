import { defineRule } from 'team-machine'

// where a new session sits in the session tree. return a session id, slug or
// agent name (or several, the first live one winning) to move a launch from
// request.parent: a root launch anywhere, an owned launch only inside its
// owner's subtree. e.g. scheduled jobs under a standing agent:
//   if (request.launcher === 'service') return { parent: ['system-brain', 'coordinator'] }
export default defineRule<'session-parent'>(() => ({}))
