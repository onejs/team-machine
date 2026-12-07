// daemon GET bodies the demo fixture answers in place of a daemon, keyed by the
// exact request path and query the client sends.
export const fixtureReads = new Map<string, string>()
