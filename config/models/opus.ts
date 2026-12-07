import { defineModel } from 'team-machine'

export default defineModel({ provider: 'claude', id: 'claude-opus-5-5', label: 'Opus 5.5', effort: { light: 'medium', standard: 'high', hard: 'high', max: 'xhigh' } })
