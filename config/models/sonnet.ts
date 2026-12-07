import { defineModel } from 'team-machine'

export default defineModel({ provider: 'claude', id: 'claude-sonnet-5-5', label: 'Sonnet 5.5', effort: { light: 'low', standard: 'medium', hard: 'high', max: 'xhigh' } })
