// guards the engine matches on every agent tool call, and the command policy it enforces.
import { defineRule } from 'team-machine'
import guards from './tool-call.guards.json'

export default defineRule<'tool-call'>({ guards })
