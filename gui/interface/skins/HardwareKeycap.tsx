import { One, useSystemScheme } from 'one'
import { Values, useValue } from 'one/values'
import { Skinned } from 'one/skin'
import {
  useEffect,
  useMemo,
  useRef,
  type ComponentProps,
  type MouseEventHandler,
  type PointerEvent,
  type ReactNode,
  type Ref,
} from 'react'
import { playHardwareSound } from './teAudio'

const PRESS_SPRING = { stiffness: 780, damping: 34, mass: 0.72 } as const
const RELEASE_SPRING = { stiffness: 540, damping: 23, mass: 0.86 } as const
const TILT_SPRING = { stiffness: 620, damping: 30, mass: 0.8 } as const

// at rest the flat MPC pad's top face sits at y = 15.0pt in a 32pt box (-1.0pt
// above vertical center) and plunges 2.15pt straight down into the gray channel on press.
const REST_ICON_Y = -1.0
const TRAVEL_ICON_Y = 3.0

type SkinnedStyle = ComponentProps<typeof Skinned>['style']

export type HardwareKeycapProps = {
  as?: 'button' | 'div'
  variant?: 'key' | 'send'
  ready?: boolean
  externalPressed?: boolean
  silent?: boolean
  ref?: Ref<HTMLElement>
  className?: string
  style?: SkinnedStyle
  type?: 'button' | 'submit' | 'reset'
  disabled?: boolean
  'aria-label'?: string
  'aria-disabled'?: boolean
  'data-testid'?: string
  'data-active'?: boolean
  'data-voice-active'?: string
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void
  onPointerUp?: (event: PointerEvent<HTMLElement>) => void
  onPointerCancel?: (event: PointerEvent<HTMLElement>) => void
  onPointerLeave?: (event: PointerEvent<HTMLElement>) => void
  onClick?: MouseEventHandler<HTMLElement>
  children?: ReactNode
}

export function HardwareKeycap({
  as = 'button',
  variant = 'key',
  ready = false,
  externalPressed,
  silent = false,
  ref,
  className,
  style,
  type,
  disabled,
  'aria-label': ariaLabel,
  'aria-disabled': ariaDisabled,
  'data-testid': testId,
  'data-active': dataActive,
  'data-voice-active': dataVoiceActive,
  onPointerDown,
  onPointerUp,
  onPointerCancel,
  onPointerLeave,
  onClick,
  children,
}: HardwareKeycapProps) {
  const scheme = useSystemScheme()
  const dark = scheme === 'dark' ? 1 : 0
  const dpr = globalThis.devicePixelRatio || 3

  const press = useValue(0)
  const tiltX = useValue(0)
  const tiltY = useValue(0)
  const isDownRef = useRef(false)

  const iconY = useMemo(
    () => Values.derive(() => REST_ICON_Y + press.get() * TRAVEL_ICON_Y),
    [press],
  )
  const iconScale = useMemo(
    () => Values.derive(() => 1 - press.get() * 0.04),
    [press],
  )
  const iconMotion = useMemo(
    () => ({ y: iconY, scale: iconScale }),
    [iconY, iconScale],
  )

  const engage = (nx = 0, ny = 0) => {
    if (isDownRef.current) return
    isDownRef.current = true
    void press.setSource(Values.spring(1, PRESS_SPRING))
    void tiltX.setSource(Values.spring(nx, TILT_SPRING))
    void tiltY.setSource(Values.spring(ny, TILT_SPRING))
    if (!silent) {
      playHardwareSound(variant === 'send' && ready ? 'sendDown' : 'keyDown')
    }
    void One.Haptics.impact(variant === 'send' && ready ? 'medium' : 'light')
  }

  const release = () => {
    if (!isDownRef.current) return
    isDownRef.current = false
    void press.setSource(Values.spring(0, RELEASE_SPRING))
    void tiltX.setSource(Values.spring(0, TILT_SPRING))
    void tiltY.setSource(Values.spring(0, TILT_SPRING))
    if (!silent) {
      playHardwareSound('keyUp')
    }
  }

  useEffect(() => {
    if (externalPressed === undefined) return
    if (externalPressed) engage(0, 0)
    else release()
  }, [externalPressed])

  const handlePointerDown = (event: PointerEvent<HTMLElement>) => {
    let nx = 0
    let ny = 0
    const target = event.currentTarget
    if (target && typeof target.getBoundingClientRect === 'function') {
      const rect = target.getBoundingClientRect()
      if (rect.width > 0 && rect.height > 0 && Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
        nx = Math.max(-1, Math.min(1, ((event.clientX - rect.left) / rect.width - 0.5) * 2))
        ny = Math.max(-1, Math.min(1, ((event.clientY - rect.top) / rect.height - 0.5) * 2))
      }
    }
    engage(nx, ny)
    onPointerDown?.(event)
  }

  const handlePointerUp = (event: PointerEvent<HTMLElement>) => {
    release()
    onPointerUp?.(event)
  }

  const handlePointerCancel = (event: PointerEvent<HTMLElement>) => {
    release()
    onPointerCancel?.(event)
  }

  const handlePointerLeave = (event: PointerEvent<HTMLElement>) => {
    release()
    onPointerLeave?.(event)
  }

  const skinState = useMemo(
    () => ({
      dark,
      dpr,
      press,
      tiltX,
      tiltY,
      ready: ready ? 1 : 0,
    }),
    [dark, dpr, press, tiltX, tiltY, ready],
  )

  return (
    <Skinned
      as={as}
      ref={ref as Ref<never>}
      skin={variant === 'send' ? 'composer.send' : 'composer.key'}
      state={skinState}
      className={className}
      style={style}
      type={type}
      disabled={disabled}
      aria-label={ariaLabel}
      aria-disabled={ariaDisabled}
      data-testid={testId}
      data-active={dataActive}
      data-voice-active={dataVoiceActive}
      onPointerDown={handlePointerDown}
      onPointerUp={handlePointerUp}
      onPointerCancel={handlePointerCancel}
      onPointerLeave={handlePointerLeave}
      onClick={onClick}
    >
      <div
        motion={iconMotion}
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'center',
          // a div key frames a control of its own, which has to keep its touches
          pointerEvents: as === 'div' ? undefined : 'none',
          position: 'relative',
          zIndex: 1,
        }}
      >
        {children}
      </div>
    </Skinned>
  )
}
