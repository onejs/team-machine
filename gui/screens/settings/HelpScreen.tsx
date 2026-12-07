import { useRouter, style } from 'one'
import { memo } from 'react'
import { useSafeAreaInsets } from 'one'
import { ChevronLeft } from '~/interface/icons/lucide'
import { GlassIconButton } from '~/interface/tm/GlassIconButton'
import { navigateBack } from '~/interface/tm/mobile/navBack'
import { HELP_INTRO, HELP_SECTIONS } from '~/interface/tm/mobile/help/helpContent'
import { column, fill, quietScroll, row, scrollY, textSize } from '~/interface/layout'

const helpScreen = style(column, fill, { backgroundColor: 'var(--color1)' })

const helpScroll = style(scrollY, quietScroll)

const helpScreenColumn = style(column, {
  paddingLeft: 'var(--c-space-4)',
  paddingRight: 'var(--c-space-4)',
  gap: 'var(--c-space-5)',
})

const helpScreenRow = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-1)',
})

const helpTextBox = style({
  ...(process.env.VXRN_PLATFORM === 'ios' && { paddingBottom: 'var(--hairline)' }),
})

const helpScreenText = style(textSize[9], helpTextBox, { fontWeight: '800', color: 'var(--color12)' })

const helpBodyTracking = style({
  ...(process.env.VXRN_PLATFORM === 'ios' && { letterSpacing: '-0.016em' }),
})

const helpScreenText2 = style(textSize[5], helpTextBox, helpBodyTracking, {
  color: 'var(--color11)',
  lineHeight: '24px',
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
})

const helpScreenColumn2 = style(column, { gap: 'var(--c-space-2)', paddingTop: 'var(--c-space-2)' })

const helpScreenText3 = style(textSize[6], helpTextBox, {
  fontWeight: '700',
  color: 'var(--color12)',
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
})

const helpScreenText4 = style(textSize[4], helpTextBox, helpBodyTracking, {
  color: 'var(--color11)',
  lineHeight: '22px',
  paddingLeft: 'var(--c-space-2)',
  paddingRight: 'var(--c-space-2)',
})

// the Help screen pushed from the overview's More menu: a plain reading
// screen, same header build as Settings (back chevron + title), then one
// headed block per term. prose lives in help/helpContent.ts; this file is
// layout only.
export const HelpScreen = memo(function HelpScreen() {
  const router = useRouter()
  const insets = useSafeAreaInsets()
  return (
    <div {...helpScreen} data-testid="help-screen">
      <div {...helpScroll}>
        <div
          {...helpScreenColumn}
          style={{ paddingTop: insets.top + 6, paddingBottom: insets.bottom + 40 }}
        >
          <div {...helpScreenRow}>
            <GlassIconButton label="Back" onPress={() => navigateBack(router)} size={38}>
              <ChevronLeft size={20} color="color11" />
            </GlassIconButton>
            <span {...helpScreenText}>
              Help
            </span>
          </div>
          <span {...helpScreenText2}>
            {HELP_INTRO}
          </span>
          {HELP_SECTIONS.map((section) => (
            <div {...helpScreenColumn2} key={section.id} data-testid={`help-section-${section.id}`}>
              <span {...helpScreenText3}>
                {section.title}
              </span>
              {section.paragraphs.map((paragraph, index) => (
                <span {...helpScreenText4} key={`${section.id}-${index}`}>
                  {paragraph}
                </span>
              ))}
            </div>
          ))}
        </div>
      </div>
    </div>
  )
})
