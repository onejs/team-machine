import { defineModel } from 'team-machine'

export default defineModel({ provider: 'claude', id: 'claude-fable-5-2', label: 'Fable 5.2', effort: { light: 'medium', standard: 'high', hard: 'xhigh', max: 'xhigh' } })
