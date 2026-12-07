import { defineModel } from 'team-machine'

export default defineModel({ provider: 'agy', id: 'gemini-4-hydrogen', label: 'Gemini 4 Hydrogen', effort: { light: 'low', standard: 'medium', hard: 'high', max: 'xhigh' } })
