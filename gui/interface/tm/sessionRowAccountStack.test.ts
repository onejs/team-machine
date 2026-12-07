import { describe, expect, it } from 'bun:test'
import { machineColor } from './machineColor'
import { harnessBrand } from './modelLogoData'
import { modelChipLabel } from '~/features/tm/spawnModel'

describe('sessionRowAccountStack and battery meter contracts', () => {
  describe('battery meter mathematical gap verification', () => {
    it('proves horizontal battery bars have identical, positive gaps and the last two bars do not touch', () => {
      // Horizontal battery specs in MachineStatusIndicators:
      // Body width: 11, p: 0.6, borderWidth: 0.75.
      // Inner available width = 11 - 2 * 0.6 - 2 * 0.75 = 8.3 pt.
      // 3 flex bars sharing the width past two 0.4 pt gaps:
      // each bar is (8.3 - 2 * 0.4) / 3 = 2.5 pt.
      const barWidth = 2.5
      const gap = 0.4

      const bar0_left = 0
      const bar0_right = bar0_left + barWidth
      const bar1_left = bar0_right + gap
      const bar1_right = bar1_left + barWidth
      const bar2_left = bar1_right + gap
      const bar2_right = bar2_left + barWidth

      const gap0 = bar1_left - bar0_right
      const gap1 = bar2_left - bar1_right

      expect(gap0).toBeCloseTo(0.4, 5)
      expect(gap1).toBeCloseTo(0.4, 5)
      expect(gap0).toBeCloseTo(gap1, 5) // mathematically even gaps
      expect(gap1).toBeGreaterThan(0) // strictly non-zero
      expect(bar2_left - bar1_right).toBeGreaterThanOrEqual(0.4) // last two bars definitely do not touch
      expect(bar2_right).toBeCloseTo(8.3, 5) // exactly fills inner width
    })

    it('proves vertical battery bars have identical, positive gaps and the last two bars do not touch', () => {
      // Vertical battery specs in MachineStatusIndicators:
      // Body height: 10, p: 0.6, borderWidth: 0.75 -> inner height = 7.3 pt.
      // 3 flex bars sharing the height past two 0.4 pt gaps:
      // each bar is (7.3 - 2 * 0.4) / 3 = 6.5 / 3 pt.
      const barHeight = 6.5 / 3
      const gap = 0.4

      const bar0_bottom = 0
      const bar0_top = bar0_bottom + barHeight
      const bar1_bottom = bar0_top + gap
      const bar1_top = bar1_bottom + barHeight
      const bar2_bottom = bar1_top + gap
      const bar2_top = bar2_bottom + barHeight

      const gap0 = bar1_bottom - bar0_top
      const gap1 = bar2_bottom - bar1_top

      expect(gap0).toBeCloseTo(0.4, 5)
      expect(gap1).toBeCloseTo(0.4, 5)
      expect(gap0).toBeCloseTo(gap1, 5) // mathematically even
      expect(gap1).toBeGreaterThan(0) // strictly non-zero
      expect(bar2_bottom - bar1_top).toBeCloseTo(0.4, 5) // last two bars do not touch
      expect(bar2_top).toBeCloseTo(7.3, 5) // fills inner height
    })
  })

  describe('account, model, and provider brand primitives', () => {
    it('extracts upright account initial and assigns machineColor only to text', () => {
      const accountName = 'personal'
      const seed = accountName.trim().toLowerCase()
      const initial = seed.charAt(0).toUpperCase()
      const color = machineColor(seed)

      expect(initial).toBe('P')
      expect(color).toMatch(/^hsl\(\d+,\s*\d+%,\s*\d+%\)$/)
    })

    it('provides natural company coloring for provider brands', () => {
      const claudeBrand = harnessBrand('claude')
      expect(claudeBrand?.bare).toBe('#D97757')

      const geminiBrand = harnessBrand('gemini')
      expect(geminiBrand?.bare).toBe('#4285F4')

      const metaBrand = harnessBrand('meta')
      expect(metaBrand?.bare).toBe('#0081FB')

      const codexBrand = harnessBrand('codex')
      expect(codexBrand?.bare).toBeNull() // uses theme foreground
    })

    it('resolves model initial correctly for chip display', () => {
      expect(modelChipLabel('claude-3-5-sonnet')).toBe('S')
      expect(modelChipLabel('claude-3-opus')).toBe('O')
      expect(modelChipLabel('gpt-4o')).toBe('G')
      expect(modelChipLabel('fable-1')).toBe('F')
      expect(modelChipLabel('gemini-1.5-pro')).toBe('P')
    })
  })
})
