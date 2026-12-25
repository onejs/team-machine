import { systemColor } from 'one'
import { createContext, useContext, type ReactNode } from 'react'
import { DECK_ACTION_CELL_H, DECK_ACTIONS_H, DECK_SHEET_RADIUS } from './floatingPipStack'
import { PIP_BODY_RADIUS } from './PipCardChrome.native'
import './floating-pip.css'

// the expanded card's face as the deck draws it: its width and the heights of
// its header and body, so a card drawn small elsewhere is the same picture.
export type PipCardFaceGeometry = { width: number; headerH: number; bodyH: number; compact: boolean }

export const PipCardFaceContext = createContext<PipCardFaceGeometry | null>(null)

export function usePipCardFace() {
  const geometry = useContext(PipCardFaceContext)
  if (!geometry) throw new Error('PipCardFace requires FloatingPipProvider')
  return geometry
}

// glass switches off while its card is partly transparent, and Home's row of small
// copies pays for each live blur whenever the list returns, so both stand on a solid sheet.
const SOLID_SHEET = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0, backgroundColor: systemColor.secondarySystemBackground } as const

// the expanded card's sheet, header and body at the card's own size: a still
// copy a caller scales down whole, or with its actions as `footer` a live card.
export function PipCardFace({ header, children, footer, bar }: { header: ReactNode; children: ReactNode; footer?: ReactNode; bar?: ReactNode }) {
  const { width, headerH, bodyH } = usePipCardFace()
  const height = headerH + bodyH + (footer ? DECK_ACTIONS_H : 0)
  const sheet = { height, borderRadius: DECK_SHEET_RADIUS, overflow: 'hidden' } as const
  const surface = { top: headerH, height: bodyH, borderRadius: PIP_BODY_RADIUS }
  return (
    <div style={{ position: 'absolute', top: 0, left: 0, width, height, pointerEvents: footer ? 'auto' : 'none' }} aria-hidden={!footer}>
      <div className="tm-pip-sheet" style={sheet}>
        <div style={SOLID_SHEET} />
      </div>
      <div className="tm-pip-sheet-header" style={{ height: headerH }}>{header}</div>
      <div className="tm-pip-sheet" style={{ ...sheet, zIndex: 2 }}>
        <div className="tm-pip-content-surface" style={surface} />
      </div>
      <div className="tm-pip-clip" style={surface}>
        <div className="tm-pip-content" style={{ width, height: bodyH }}>{children}</div>
      </div>
      {bar ? <div style={{ position: 'absolute', zIndex: 4, top: headerH, left: 0, right: 0, height: bodyH, pointerEvents: 'box-none' as never }}>{bar}</div> : null}
      {footer ? <div style={{ position: 'absolute', zIndex: 3, top: headerH + bodyH, left: 0, right: 0, height: DECK_ACTION_CELL_H, display: 'flex', flexDirection: 'column' }}>{footer}</div> : null}
    </div>
  )
}
