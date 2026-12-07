import { expect, test } from 'bun:test'
import {
  CLAUDE_PATH,
  DEEPSEEK_PATH,
  GEMINI_PATH,
  GROK_PATH,
  HARNESS_FALLBACK_PALETTE,
  META_PATH,
  MISTRAL_PATH,
  OPENAI_PATH,
  OPENCODE_PATH,
  PI_PATH,
  XAI_PATH,
  fallbackHarnessColor,
  harnessBrand,
  harnessInitials,
  harnessLogoPath,
  harnessLogoSvg,
} from './modelLogoData'

test('harnessLogoPath maps known harnesses and AGY/Google to their respective paths', () => {
  expect(harnessLogoPath('agy')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('gemini')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('google')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('antigravity')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('claude')).toBe(CLAUDE_PATH)
  expect(harnessLogoPath('anthropic')).toBe(CLAUDE_PATH)
  expect(harnessLogoPath('codex')).toBe(OPENAI_PATH)
  expect(harnessLogoPath('openai')).toBe(OPENAI_PATH)
  expect(harnessLogoPath('deepseek')).toBe(DEEPSEEK_PATH)
  expect(harnessLogoPath('opencode')).toBe(OPENCODE_PATH)
  expect(harnessLogoPath('pi')).toBe(PI_PATH)
  expect(harnessLogoPath('grok')).toBe(GROK_PATH)
  expect(harnessLogoPath('xai')).toBe(XAI_PATH)
  expect(harnessLogoPath('meta')).toBe(META_PATH)
  expect(harnessLogoPath('llama')).toBe(META_PATH)
  expect(harnessLogoPath('muse')).toBe(META_PATH)
  expect(harnessLogoPath('mistral')).toBe(MISTRAL_PATH)
})

test('harnessLogoPath recognizes keywords in custom runner names', () => {
  expect(harnessLogoPath('my-gemini-runner')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('agy-flash')).toBe(GEMINI_PATH)
  expect(harnessLogoPath('custom-claude-agent')).toBe(CLAUDE_PATH)
  expect(harnessLogoPath('project:openai-wrapper')).toBe(OPENAI_PATH)
  expect(harnessLogoPath('deepseek-r1')).toBe(DEEPSEEK_PATH)
  expect(harnessLogoPath('grok-beta')).toBe(GROK_PATH)
  expect(harnessLogoPath('unknown-runner')).toBe('')
})

test('harnessBrand returns Google Blue for AGY and Gemini', () => {
  const agyBrand = harnessBrand('agy')
  expect(agyBrand).toEqual({ tile: '#4285F4', mark: '#FFFFFF', bare: '#4285F4' })

  const geminiBrand = harnessBrand('gemini')
  expect(geminiBrand).toEqual({ tile: '#4285F4', mark: '#FFFFFF', bare: '#4285F4' })

  const googleBrand = harnessBrand('google')
  expect(googleBrand).toEqual({ tile: '#4285F4', mark: '#FFFFFF', bare: '#4285F4' })
})

test('harnessBrand returns correct brands for major known providers', () => {
  expect(harnessBrand('claude')).toEqual({ tile: '#D97757', mark: '#FFF7ED', bare: '#D97757' })
  expect(harnessBrand('codex')).toEqual({ tile: '#000000', mark: '#FFFFFF', bare: null })
  expect(harnessBrand('deepseek')).toEqual({ tile: '#0066FF', mark: '#FFFFFF', bare: '#0066FF' })
  expect(harnessBrand('llama')).toEqual({ tile: '#0081FB', mark: '#FFFFFF', bare: '#0081FB' })
  expect(harnessBrand('mistral')).toEqual({ tile: '#FF7000', mark: '#FFFFFF', bare: '#FF7000' })
  expect(harnessBrand('grok')).toEqual({ tile: '#000000', mark: '#FFFFFF', bare: null })
})

test('harnessBrand matches keywords in custom runner strings', () => {
  expect(harnessBrand('my-google-bot')?.tile).toBe('#4285F4')
  expect(harnessBrand('llama-3-70b')?.tile).toBe('#0081FB')
  expect(harnessBrand('mistral-nemo')?.tile).toBe('#FF7000')
  expect(harnessBrand('claude-instant')?.tile).toBe('#D97757')
})

test('harnessBrand deterministically hashes unknown runners to fallback palette', () => {
  const brandA1 = harnessBrand('custom-runner-a')
  const brandA2 = harnessBrand('custom-runner-a')
  const brandB = harnessBrand('custom-runner-b')

  expect(brandA1).not.toBeNull()
  expect(brandA1).toEqual(brandA2)
  expect(HARNESS_FALLBACK_PALETTE).toContain(brandA1!.tile)
  expect(brandA1!.mark).toBe('#FFFFFF')
  expect(brandA1!.bare).toBe(brandA1!.tile)

  expect(brandB).not.toBeNull()
  expect(HARNESS_FALLBACK_PALETTE).toContain(brandB!.tile)
})

test('harnessBrand returns null for empty or undefined harness', () => {
  expect(harnessBrand(undefined)).toBeNull()
  expect(harnessBrand('')).toBeNull()
  expect(harnessBrand('   ')).toBeNull()
})

test('harnessInitials extracts clean 1-2 uppercase letters', () => {
  expect(harnessInitials('agy')).toBe('AG')
  expect(harnessInitials('pi')).toBe('PI')
  expect(harnessInitials('gemini')).toBe('GE')
  expect(harnessInitials('mistral')).toBe('MI')
  expect(harnessInitials('llama')).toBe('LL')
  expect(harnessInitials('qwen')).toBe('QW')
  expect(harnessInitials('code-reviewer')).toBe('CR')
  expect(harnessInitials('my_custom_agent')).toBe('MC')
  expect(harnessInitials('project:worker')).toBe('WO')
  expect(harnessInitials('runner-fast')).toBe('FA')
  expect(harnessInitials(undefined)).toBe('B')
  expect(harnessInitials('')).toBe('B')
})

test('harnessLogoSvg produces valid SVG string for known and fallback harnesses', () => {
  const agySvg = harnessLogoSvg('agy', '#4285F4', 24)
  expect(agySvg).toContain('<svg width="24" height="24"')
  expect(agySvg).toContain(GEMINI_PATH)
  expect(agySvg).toContain('fill="#4285F4"')

  const fallbackSvg = harnessLogoSvg('custom-model', '#7C3AED', 20)
  expect(fallbackSvg).toContain('<svg width="20" height="20"')
  expect(fallbackSvg).toContain('<text')
  expect(fallbackSvg).toContain('CM')
  expect(fallbackSvg).toContain('fill="#7C3AED"')
})

test('sessionCompany correctly maps harness, model, and runner to parent companies', () => {
  const { sessionCompany, overviewModelCompanies } = require('./modelLogoData')
  expect(sessionCompany({ harness: 'claude', model: 'claude-3-7-sonnet' })).toBe('Anthropic')
  expect(sessionCompany({ harness: 'codex', model: 'gpt-4o' })).toBe('OpenAI')
  expect(sessionCompany({ harness: 'gemini', model: 'gemini-2.5-pro' })).toBe('Google')
  expect(sessionCompany({ harness: 'agy', model: 'gemini-2.0-flash' })).toBe('Google')
  expect(sessionCompany({ harness: 'grok', model: 'grok-3' })).toBe('xAI')
  expect(sessionCompany({ harness: 'deepseek', model: 'deepseek-r1' })).toBe('DeepSeek')
  expect(sessionCompany({ runner: 'claude-builder' })).toBe('Anthropic')
  expect(sessionCompany(null)).toBe('Other')

  const cards = [
    { session: { harness: 'claude', model: 'claude-3-7-sonnet' } },
    { session: { harness: 'claude', model: 'claude-3-5-haiku' } },
    { session: { harness: 'codex', model: 'o3-mini' } },
  ]
  const companies = overviewModelCompanies(cards)
  expect(companies).toEqual([
    { id: 'Anthropic', name: 'Anthropic', count: 2 },
    { id: 'OpenAI', name: 'OpenAI', count: 1 },
  ])
})

test('sessionCompany reports the backend for Claude-harness third-party runners', () => {
  const { sessionCompany } = require('./modelLogoData')
  // native Claude keeps its genuine identity.
  expect(
    sessionCompany({ harness: 'claude', model: 'claude-opus-4-8', runner: 'claude' })
  ).toBe('Anthropic')
  // Muse through the Claude harness belongs to Muse, not Anthropic.
  expect(
    sessionCompany({
      harness: 'claude',
      model: 'muse-spark-1.3-contributor',
      runner: 'muse',
      runner_schema: { presentation: { provider: 'meta' } },
      launch_receipt: { provider_id: 'meta', model: 'muse-spark-1.3-contributor' },
    })
  ).toBe('Muse')
  // DeepSeek through its Claude-compatible endpoint belongs to DeepSeek.
  expect(
    sessionCompany({
      harness: 'claude',
      model: 'deepseek-v4-flash',
      runner: 'claudedsf',
      runner_schema: { presentation: { provider: 'deepseek' } },
      launch_receipt: { provider_id: 'deepseek', model: 'deepseek-v4-flash' },
    })
  ).toBe('DeepSeek')
  // mismatch control: harness branding alone cannot tell these apart from
  // native Claude, so a harness-first read answers Anthropic for all three.
  const redirected = { harness: 'claude', model: 'muse-spark-1.3-contributor', runner: 'muse' }
  expect(redirected.harness).toBe('claude')
  expect(sessionCompany(redirected)).toBe('Muse')
})

test('backendProvider prefers runner metadata over the harness', () => {
  const { backendProvider, backendModel } = require('./modelLogoData')
  expect(backendProvider({ harness: 'claude', model: 'claude-opus-4-8' })).toBe('claude')
  expect(
    backendProvider({
      harness: 'claude',
      runner_schema: { presentation: { provider: 'Meta' } },
      launch_receipt: { provider_id: 'deepseek' },
    })
  ).toBe('deepseek')
  expect(
    backendProvider({
      harness: 'claude',
      runner_schema: { presentation: { provider: 'meta' } },
    })
  ).toBe('meta')
  expect(backendModel({ harness: 'claude', model: 'muse-spark-1.3-contributor' })).toBe(
    'muse-spark-1.3-contributor'
  )
  expect(
    backendModel({ harness: 'claude', launch_receipt: { model: 'deepseek-v4-flash' } })
  ).toBe('deepseek-v4-flash')
  expect(backendModel({ harness: 'claude' })).toBeUndefined()
})

test('sessionModel correctly maps session model to canonical labels and counts', () => {
  const { sessionModel, overviewSessionModels } = require('./modelLogoData')
  expect(sessionModel({ model: 'claude-opus-4-8' })).toBe('Opus')
  expect(sessionModel({ model: 'claude-3-7-sonnet' })).toBe('Sonnet')
  expect(sessionModel({ model: 'claude-fable-5' })).toBe('Fable')
  expect(sessionModel({ model: 'opus' })).toBe('Opus')
  expect(sessionModel({ model: 'sonnet' })).toBe('Sonnet')
  expect(sessionModel({ model: 'fable' })).toBe('Fable')
  expect(sessionModel({ model: 'gpt-5.6-sol' })).toBe('Sol')
  expect(sessionModel({ model: 'gemini-2.5-flash' })).toBe('Flash')
  expect(sessionModel(null)).toBe('Other')
  expect(sessionModel({})).toBe('Other')

  const cards = [
    { session: { model: 'claude-opus-4-8' } },
    { session: { model: 'opus' } },
    { session: { model: 'claude-3-7-sonnet' } },
  ]
  const models = overviewSessionModels(cards)
  expect(models).toEqual([
    { id: 'Opus', name: 'Opus', count: 2 },
    { id: 'Sonnet', name: 'Sonnet', count: 1 },
  ])
})

test('session attribution correctly identifies Codex coordinator vs genuine Muse session', () => {
  const { backendProvider, sessionCompany } = require('./modelLogoData')
  const { modelDisplayLabel, modelChipLabel } = require('~/features/tm/spawnModel')

  // The coordinator session row produced by Zero after relaunch
  const coordinatorSession = {
    harness: 'codex',
    runner: 'codex-sol-low',
    model: 'gpt-5.6-sol',
    effort: 'low',
    runner_schema: {
      presentation: { provider: 'codex', label: 'codex-sol-low' },
    },
    launch_receipt: {
      provider_id: 'codex',
      runner_id: 'codex-sol-low',
      model: 'gpt-5.6-sol',
    },
    launch_account: {
      provider: 'codex',
      name: 'work',
    },
  }

  expect(backendProvider(coordinatorSession)).toBe('codex')
  expect(sessionCompany(coordinatorSession)).toBe('OpenAI')
  expect(modelDisplayLabel(coordinatorSession.model)).toBe('Sol')
  expect(modelChipLabel(coordinatorSession.model)).toBe('S')

  // Negative control: a genuinely Muse session
  const genuineMuseSession = {
    harness: 'muse',
    runner: 'muse-max',
    model: 'muse-spark-1.3-contributor',
    effort: 'max',
    runner_schema: {
      presentation: { provider: 'muse', label: 'muse-max' },
    },
    launch_receipt: {
      provider_id: 'muse',
      runner_id: 'muse-max',
      model: 'muse-spark-1.3-contributor',
    },
    launch_account: {
      provider: 'muse',
      name: 'personal',
    },
  }

  expect(backendProvider(genuineMuseSession)).toBe('muse')
  expect(sessionCompany(genuineMuseSession)).toBe('Muse')
  expect(modelDisplayLabel(genuineMuseSession.model)).toBe('Spark')
  expect(modelChipLabel(genuineMuseSession.model)).toBe('S')
})
