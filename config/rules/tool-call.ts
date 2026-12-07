// guards the engine matches on every agent tool call, before the call runs.
// shell-aware guards inspect executable shell commands and ignore quoted data.
import { defineRule } from 'team-machine'
import guards from './tool-call.guards.json'

export default defineRule<'tool-call'>({ guards })
