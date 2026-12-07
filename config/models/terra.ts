import { defineModel } from 'team-machine'

export default defineModel({ provider: 'codex', id: 'gpt-6.1-terra', label: 'Terra 6.1', effort: { light: 'low', standard: 'medium', hard: 'high', max: 'xhigh' }, compatibleWith: { effort: ['low', 'medium', 'high', 'xhigh', 'max'] } })
