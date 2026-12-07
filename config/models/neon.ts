import { defineModel } from 'team-machine'

export default defineModel({ provider: 'agy', id: 'gemini-4-neon', label: 'Gemini 4 Neon', effort: { light: 'medium', standard: 'high', hard: 'high', max: 'xhigh' } })
