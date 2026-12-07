import { defineModel } from 'team-machine'

export default defineModel({ provider: 'codex', id: 'gpt-6.2-astra', label: 'Astra 6.2', effort: { light: 'medium', standard: 'high', hard: 'xhigh', max: 'xhigh' }, compatibleWith: { effort: ['low', 'medium', 'high', 'xhigh', 'max'] } })
