import { defineModel } from 'team-machine'

export default defineModel({ provider: 'codex', id: 'gpt-6.2-sol', label: 'Sol 6.2', effort: { light: 'low', standard: 'medium', hard: 'high', max: 'xhigh' }, compatibleWith: { effort: ['low', 'medium', 'high', 'xhigh', 'max'] } })
