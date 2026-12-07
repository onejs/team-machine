import { systemColor } from 'one'
import * as UI from 'one/ui'
import { useCallback, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { X as XIcon } from '~/interface/icons/lucide'
import { IS_MACOS } from '~/features/tm/platform'
import { DialogActions } from './DialogActions'
import type { DialogProps } from '~/interface/tm/dialogTypes'
import '../interface/tm/dialog.css'

export type { DialogAction, DialogProps } from '~/interface/tm/dialogTypes'

const SHAKE_MS = 360

// the Mac's dialogs take the window ground with a large corner, as sheets do
const panelStyle = IS_MACOS
  ? { background: '-apple-system-window-background', borderColor: systemColor.separator, borderRadius: 14 }
  : undefined

// every web and Mac dialog: the page dims and stops taking clicks, the card sits
// on the raised surface menus use, and below One's compact width it presents as
// a bottom sheet. the browser's modal dialog traps focus and returns it to the
// trigger. callers fill the body and name their actions; the header and footer
// rows are drawn here.
export function Dialog({
  open,
  onOpenChange,
  title,
  subtitle,
  icon,
  children,
  primary,
  secondary,
  leading,
  dismissable = true,
  closeLabel = 'Close',
  width = 440,
  role,
}: DialogProps) {
  const [shaking, setShaking] = useState(false)
  const shakeTimer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const shake = useCallback(() => {
    clearTimeout(shakeTimer.current)
    setShaking(false)
    requestAnimationFrame(() => {
      setShaking(true)
      shakeTimer.current = setTimeout(() => setShaking(false), SHAKE_MS)
    })
  }, [])

  const handleOpenChange = useCallback(
    (next: boolean, details: { reason: string; cancel: () => void }) => {
      if (!next && !dismissable && details.reason !== 'close-press') {
        details.cancel()
        shake()
        return
      }
      onOpenChange(next)
    },
    [dismissable, onOpenChange, shake],
  )

  const hasFooter = !!(primary || secondary || leading)

  return (
    <UI.Dialog.Root
      open={open}
      onOpenChange={handleOpenChange}
      presentation="adaptive"
    >
      <UI.Dialog.Viewport className="tm-dialog" role={role}>
        <UI.Dialog.Backdrop className="tm-dialog-backdrop" />
        <UI.Dialog.Popup
          className="tm-dialog-popup"
          data-shake={shaking ? '' : undefined}
          style={{ width, ...panelStyle }}
        >
          <div className="tm-dialog-header">
            <div className="tm-dialog-title-row">
              {icon}
              <UI.Dialog.Title className="tm-dialog-title">{title}</UI.Dialog.Title>
            </div>
            {subtitle ? (
              <UI.Dialog.Description className="tm-dialog-subtitle">{subtitle}</UI.Dialog.Description>
            ) : null}
          </div>
          {children ? <DialogBody>{children}</DialogBody> : null}
          {hasFooter ? (
            <div className="tm-dialog-footer">
              <DialogActions leading={leading} secondary={secondary} primary={primary} />
            </div>
          ) : null}
          {/* last in focus order: the first field takes focus when the dialog opens */}
          <UI.Dialog.Close className="tm-dialog-close" aria-label={closeLabel}>
            <XIcon size={15} color="color10" />
          </UI.Dialog.Close>
        </UI.Dialog.Popup>
      </UI.Dialog.Viewport>
    </UI.Dialog.Root>
  )
}

// scrolls when the card is shorter than its content, fading whichever edge has
// more to scroll
function DialogBody({ children }: { children: ReactNode }) {
  const bodyRef = useRef<HTMLDivElement>(null)
  const contentRef = useRef<HTMLDivElement>(null)
  const [fade, setFade] = useState({ top: false, bottom: false })
  const update = useCallback(() => {
    const body = bodyRef.current
    if (!body) return
    const top = body.scrollTop > 1
    const bottom = body.scrollTop + body.clientHeight < body.scrollHeight - 1
    setFade((prev) => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }))
  }, [])
  useLayoutEffect(() => {
    const body = bodyRef.current
    const content = contentRef.current
    if (!body || !content) return
    update()
    const observer = new ResizeObserver(update)
    observer.observe(body)
    observer.observe(content)
    return () => observer.disconnect()
  }, [update])
  return (
    <div
      ref={bodyRef}
      className="tm-dialog-body"
      data-fade-top={fade.top ? '' : undefined}
      data-fade-bottom={fade.bottom ? '' : undefined}
      onScroll={update}
    >
      <div ref={contentRef} className="tm-dialog-content">{children}</div>
    </div>
  )
}
