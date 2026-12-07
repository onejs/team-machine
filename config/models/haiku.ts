import { defineModel } from 'team-machine'

export default defineModel({ provider: 'claude', id: 'claude-haiku-5-5', label: 'Haiku 5.5', effort: { light: 'low', standard: 'medium', hard: 'high', max: 'xhigh' } })
