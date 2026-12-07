import { CheckCircle, Info, TriangleAlert, X, XCircle } from '~/interface/icons/lucide'
import { style } from 'one'
import { Toast } from 'one/ui'
import type { ReactNode } from 'react'
import { Glass } from '~/ui/Glass'
import { column, cover, fill, row, singleLine, textSize } from '~/interface/layout'
import { TopLayer } from './topLayer'
import { TOUCH_DISMISS, useToastViewportStyle } from './toastPlacement'

export type ToastType = 'error' | 'warning' | 'info' | 'success'

export type ToastAction = {
  label: string
  onPress: () => void
  dismissOnPress?: boolean
}

export type ToastOptions = {
  type?: ToastType
  description?: string
  duration?: number
  action?: ToastAction
  onDismiss?: () => void
  id?: string | number
  // tap anywhere on the banner body (not the close button) runs this
  onPress?: () => void
  // small muted caption line under the message
  meta?: string
}

type ToastData = {
  onPress?: () => void
  meta?: string
}
type ToastEntry = ReturnType<typeof Toast.useToastManager>['toasts'][number]

// one manager for the app, so code outside React can raise a toast.
const toasts = Toast.createToastManager()
let raised = 0

export function showToast(title: string, options: ToastOptions = {}) {
  const { type, description, duration, action, id, onPress, onDismiss, meta } = options
  const toastId = id === undefined ? `toast-${++raised}` : String(id)
  return toasts.add({
    title,
    description,
    type,
    timeout: duration,
    id: toastId,
    onClose: onDismiss,
    actionProps: action
      ? {
          children: action.label,
          onClick: () => {
            action.onPress()
            if (action.dismissOnPress !== false) toasts.close(toastId)
          },
        }
      : undefined,
    data: { onPress, meta } satisfies ToastData,
  })
}

export function hideToast(id?: string | number) {
  toasts.close(id === undefined ? undefined : String(id))
}

// the toast card uses the mobile kit's styling: liquid glass, tinted by the
// toast's type, compact two-line type, stacked top center on iPhone where a
// swipe dismisses it (so only pointer platforms draw a close).
const TOAST_RADIUS = 12

const toastHues: Partial<Record<string, string>> = {
  success: 'green',
  error: 'red',
  warning: 'yellow',
}

const toastIcons: Record<string, (color: string) => ReactNode> = {
  success: (color) => <CheckCircle size={18} color={color} />,
  error: (color) => <XCircle size={18} color={color} />,
  warning: (color) => <TriangleAlert size={18} color={color} />,
  info: (color) => <Info size={18} color={color} />,
}

const toastStack = style(column, { gap: 8, pointerEvents: 'none' })

const toastCard = style({
  width: '100%',
  maxWidth: 420,
  borderRadius: TOAST_RADIUS,
  pointerEvents: 'auto',
  boxShadow: '0 4px 12px rgba(0, 0, 0, 0.18)',
})

const toastTint = style(cover, { opacity: 0.2 })

const toastBody = style(row, {
  gap: 11,
  alignItems: 'center',
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 13,
  paddingRight: TOUCH_DISMISS ? 13 : 4,
})

const toastPressable = style(row, fill, { gap: 11, alignItems: 'center', minWidth: 0 })

const toastPressableActive = style(toastPressable, {
  position: 'relative',
  opacity: { default: 1, active: 0.6 },
  '--one-hit-slop': 6,
})

const toastContentColumn = style(column, fill, { gap: 1, minWidth: 0 })

const toastTitle = style(textSize[1], { fontSize: 13, lineHeight: '17px', fontWeight: '600', color: 'var(--color12)' })

const toastDescription = style(textSize[1], { fontSize: 13, lineHeight: '17px', color: 'var(--color11)' })

const toastMeta = style(textSize[1], singleLine, { color: 'var(--color8)' })

const toastAction = style(textSize[2], {
  alignSelf: 'flex-start',
  marginTop: 4,
  paddingTop: 4,
  paddingBottom: 4,
  paddingLeft: 0,
  paddingRight: 0,
  border: 'none',
  background: 'transparent',
  fontWeight: '700',
})

const toastClose = style(row, {
  width: 28,
  height: 28,
  alignItems: 'center',
  justifyContent: 'center',
  border: 'none',
  borderRadius: 999,
  background: { default: 'transparent', hover: 'var(--color3)' },
})

function ToastCard({ toast }: { toast: ToastEntry }) {
  const hue = toast.type ? toastHues[toast.type] : undefined
  const ink = hue ? `${hue}10` : 'color10'
  const icon = toast.type ? toastIcons[toast.type]?.(ink) : null
  const { onPress, meta }: ToastData = toast.data ?? {}
  return (
    <Toast.Root toast={toast} {...toastCard}>
      <Glass radius={TOAST_RADIUS} variant="regular" style={{ borderRadius: TOAST_RADIUS, overflow: 'hidden' }}>
        {hue ? <div {...toastTint} style={{ backgroundColor: `var(--${hue}6)` }} /> : null}
        <Toast.Content {...toastBody}>
          <div
            {...(onPress ? toastPressableActive : toastPressable)}
            data-tm-clickable={Boolean(onPress)}
            onClick={
              onPress
                ? () => {
                    onPress()
                    toasts.close(toast.id)
                  }
                : undefined
            }
          >
            {icon}
            <div {...toastContentColumn}>
              <Toast.Title {...toastTitle} />
              <Toast.Description {...toastDescription} />
              {meta ? <span {...toastMeta}>{meta}</span> : null}
              <Toast.Action {...toastAction} style={{ color: `var(--${ink})` }} />
            </div>
          </div>
          {TOUCH_DISMISS ? null : (
            <Toast.Close {...toastClose} aria-label="Close notification">
              <X size={14} color="color9" />
            </Toast.Close>
          )}
        </Toast.Content>
      </Glass>
    </Toast.Root>
  )
}

function ToastStack() {
  const { toasts: shown } = Toast.useToastManager()
  const placement = useToastViewportStyle()
  const visible = shown.filter((toast) => !toast.limited)
  return (
    <Toast.Viewport {...style(placement, toastStack)}>
      {visible.map((toast) => <ToastCard key={toast.id} toast={toast} />)}
    </Toast.Viewport>
  )
}

export function ToastProvider({ children }: { children: ReactNode }) {
  return (
    <Toast.Provider toastManager={toasts} timeout={4000} limit={4}>
      <TopLayer>
        <ToastStack />
      </TopLayer>
      {children}
    </Toast.Provider>
  )
}
