import { style, systemColor } from 'one'
import { memo } from 'react'
import { row, singleLine } from '~/interface/layout'
import type { AgentCommand } from './composerModel'

const ROW_HEIGHT = 40
// the highlight stands off the composer's edge; the text keeps the input's edge.
const ROW_MARGIN = 6

// the agent's own slash commands for the draft's leading `/word`, as rows inside
// the composer, which grows to hold them. `inset` is the input text's left edge
// and `selected` the keyboard's row.
export const ComposerSlashCommands = memo(function ComposerSlashCommands({ matches, selected, inset, onSelect }: {
  matches: readonly AgentCommand[]
  selected?: number
  inset: number
  onSelect: (name: string) => void
}) {
  if (!matches.length) return null
  return (
    <div {...list} data-testid="composer-slash-commands">
      {matches.map((command, index) => (
        <button
          key={command.name}
          type="button"
          aria-label={`/${command.name}`}
          {...commandRow}
          style={{
            paddingLeft: inset - ROW_MARGIN,
            paddingRight: inset - ROW_MARGIN,
            backgroundColor: index === selected ? systemColor.tertiarySystemFill : 'transparent',
          }}
          onClick={() => onSelect(command.name)}
        >
          <span {...name}>/{command.name}</span>
          {command.description ? <span {...description}>{command.description}</span> : null}
        </button>
      ))}
    </div>
  )
})

// four and a half rows, so a longer list shows it scrolls.
// above the composer's glass, as the mention strip is.
const list = style({
  position: 'relative',
  zIndex: 1,
  display: 'flex',
  flexDirection: 'column',
  flexShrink: 0,
  maxHeight: ROW_HEIGHT * 4.5 + ROW_MARGIN,
  paddingTop: ROW_MARGIN,
  paddingLeft: ROW_MARGIN,
  paddingRight: ROW_MARGIN,
  overflowY: 'auto',
})
const commandRow = style(row, {
  alignItems: 'center',
  gap: 8,
  height: ROW_HEIGHT,
  flexShrink: 0,
  borderRadius: 10,
  borderWidth: 0,
  userSelect: 'none',
  opacity: { default: 1, active: 0.6 },
})
const text = style(singleLine, { fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: '20px' })
const name = style(text, { flexShrink: 0, color: systemColor.label })
const description = style(text, { flexShrink: 1, minWidth: 0, color: systemColor.secondaryLabel })
