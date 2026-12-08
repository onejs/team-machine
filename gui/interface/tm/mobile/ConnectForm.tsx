import { type ComponentProps, type Ref, useEffect, useRef, useState } from 'react'
import type { ConnectionStatus } from '~/features/tm/types'
import { XIcon } from '~/interface/icons/phosphor/XIcon'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, row, textSize } from '~/interface/layout'
import { ActionButton } from '../shellParts'

const submitButton = style(column, {
  height: 52, alignItems: 'center', justifyContent: 'center', borderRadius: 'var(--c-radius-6)',
  backgroundColor: 'var(--color4)', opacity: { active: 0.85 },
})
const submitButtonReady = style(submitButton, { backgroundColor: 'var(--accent9)' })

const connectManualForm = style(column, { gap: 'var(--c-space-3-5)' })

const connectFormColumn = style(column, { gap: 'var(--c-space-3)' })

const connectServerError = style(textSize[3], { color: 'var(--red10)' })

const connectFormText = style(textSize[5], { fontWeight: '700' })

const settingsTextFieldColumn = style(column, { gap: 'var(--c-space-2)' })

const settingsTextFieldText = style(textSize[3], { color: 'var(--color10)', fontWeight: '600' })

const settingsTextFieldBox = style(column, {
  height: 50,
  justifyContent: 'center',
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  borderRadius: 'var(--c-radius-5)',
  outlineColor: 'var(--accent9)',
  outlineStyle: 'solid',
})

const settingsTextFieldRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const settingsTextFieldInput = style(fill, {
  minWidth: 0,
  padding: 0,
  borderWidth: 0,
  outlineStyle: 'none',
  backgroundColor: 'transparent',
  fontFamily: 'var(--f-family)',
  fontSize: 16,
  color: 'var(--color12)',
})

// desktop settings size the form like their compact rows
const compactFormColumn = style(column, { gap: 10 })
const compactFieldColumn = style(column, { gap: 4 })
const compactFieldText = style(textSize[1], { color: 'var(--color10)', fontWeight: '600' })
const compactFieldBox = style(settingsTextFieldBox, { height: 28, paddingLeft: 8, paddingRight: 4, borderRadius: 6 })
const compactFieldInput = style(settingsTextFieldInput, { fontSize: 13 })
const compactClearButton = style(column, {
  width: 20,
  height: 20,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 99,
  backgroundColor: { default: 'var(--color4)', active: 'var(--color5)' },
})
const compactSubmitRow = style(row, { justifyContent: 'flex-end' })

const textFieldClearButton = style(column, {
  width: 32,
  height: 32,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 99,
  backgroundColor: { default: 'var(--color4)', active: 'var(--color5)' },
})

// the manual connect form — daemon URL + tunnel PIN + bearer token, stored in the
// Keychain by the caller. used inside the connect sheet (and reachable from
// settings). just the fields + the action; the surrounding chrome (sheet header,
// keyboard avoid) is the caller's. the PIN is the Cloudflare-tunnel proxy code;
// the token is the (optional) daemon bearer credential for a direct connection.
export function ConnectForm({
  initialUrl,
  initialToken,
  initialPin,
  status,
  error,
  submitLabel = 'Connect',
  autoFocus,
  compact = false,
  onConnect,
}: {
  initialUrl?: string
  initialToken?: string
  initialPin?: string
  status: ConnectionStatus
  error?: string
  submitLabel?: string
  // which field to focus on mount — 'pin' after a scanned tunnel URL prefilled it
  autoFocus?: 'url' | 'pin' | 'token'
  compact?: boolean
  onConnect: (config: { baseUrl: string; token?: string; pin?: string }) => void
}) {
  const [url, setUrl] = useState(initialUrl ?? '')
  const [pin, setPin] = useState(initialPin ?? '')
  const [token, setToken] = useState(initialToken ?? '')
  const [showRequired, setShowRequired] = useState(false)
  // preserve edits when the parent updates its initial connection values.
  const editedRef = useRef(false)
  const urlRef = useRef<HTMLInputElement>(null)
  const pinRef = useRef<HTMLInputElement>(null)
  const tokenRef = useRef<HTMLInputElement>(null)
  const connecting = status === 'connecting'
  const trimmed = url.trim()

  useEffect(() => {
    if (editedRef.current) return
    setUrl(initialUrl ?? '')
    setToken(initialToken ?? '')
    setPin(initialPin ?? '')
  }, [initialToken, initialUrl, initialPin])

  useEffect(() => {
    const field = autoFocus === 'url' ? urlRef : autoFocus === 'pin' ? pinRef : autoFocus === 'token' ? tokenRef : undefined
    field?.current?.focus()
  }, [autoFocus])

  function markEdited() {
    editedRef.current = true
    if (showRequired) setShowRequired(false)
  }

  function submit() {
    if (!trimmed) {
      // surface missing input when a person submits.
      setShowRequired(true)
      return
    }
    if (!connecting) {
      onConnect({
        baseUrl: trimmed,
        token: token.trim() || undefined,
        pin: pin.trim() || undefined,
      })
    }
  }

  return (
    <div {...connectManualForm} data-testid="connect-manual-form">
      <div {...(compact ? compactFormColumn : connectFormColumn)}>
        <SettingsTextField
          compact={compact}
          testID="connect-url-input"
          label="Daemon URL"
          value={url}
          inputRef={urlRef}
          onValueChange={(next) => { markEdited(); setUrl(next) }}
          placeholder="http://mac.local:7777 or https://..."
          autoCapitalize="none"
          inputMode="url"
          enterKeyHint="next"
          onSubmit={() => pinRef.current?.focus()}
        />
        <SettingsTextField
          compact={compact}
          testID="connect-pin-input"
          label="PIN"
          inputRef={pinRef}
          value={pin}
          onValueChange={(next) => { markEdited(); setPin(next) }}
          placeholder="Optional tunnel PIN"
          autoCapitalize="none"
          autoComplete="one-time-code"
          enterKeyHint="next"
          onSubmit={() => tokenRef.current?.focus()}
        />
        <SettingsTextField
          compact={compact}
          testID="connect-token-input"
          label="Token"
          inputRef={tokenRef}
          value={token}
          onValueChange={(next) => { markEdited(); setToken(next) }}
          placeholder="Optional access token"
          type="password"
          autoCapitalize="none"
          enterKeyHint="go"
          onSubmit={submit}
        />
      </div>

      {error && status === 'error' ? (
        <span {...connectServerError} data-testid="connect-server-error">
          {error}
        </span>
      ) : showRequired ? (
        <span {...connectServerError} data-testid="connect-url-required-error">
          Enter a daemon URL.
        </span>
      ) : null}

      {compact ? (
        <div {...compactSubmitRow}>
          <ActionButton
            label={connecting ? 'Connecting…' : submitLabel}
            primary
            disabled={!trimmed || connecting}
            onPress={submit}
            testID="connect-submit"
          />
        </div>
      ) : null}
      {/* the accent fill is the "ready to submit" affordance — a neutral solid when
          the form isn't submittable, so a dimmed accent never reads as a primary. */}
      {compact ? null : <UI.Button
        {...(trimmed ? submitButtonReady : submitButton)}
        data-testid="connect-submit"
        onClick={submit}
        aria-label={submitLabel}
        aria-disabled={!trimmed || connecting}
      >
        {connecting ? (
          <UI.Spinner data-testid="connect-connecting-spinner" color={trimmed ? 'var(--accent12)' : 'var(--color9)'} />
        ) : (
          <span
            {...connectFormText}
            style={{ color: trimmed ? 'var(--accent12)' : 'var(--color9)' }}
          >
            {submitLabel}
          </span>
        )}
      </UI.Button>}
    </div>
  )
}

export function SettingsTextField({
  compact = false,
  label,
  inputRef,
  testID,
  value,
  onValueChange,
  onSubmit,
  ...input
}: {
  compact?: boolean
  label: string
  inputRef?: Ref<HTMLInputElement>
  testID?: string
  value: string
  onValueChange: (value: string) => void
  // Return on the keyboard
  onSubmit?: () => void
} & Pick<
  ComponentProps<'input'>,
  'type' | 'placeholder' | 'inputMode' | 'enterKeyHint' | 'autoCapitalize' | 'autoComplete'
>) {
  const hasValue = value.length > 0
  // focus ring is an OUTLINE, not a border — a transparent border still renders
  // black on the native renderer, and outline doesn't affect layout so focus
  // never shifts it: zero width when blurred = no ring drawn at all.
  const [focused, setFocused] = useState(false)
  return (
    <div {...(compact ? compactFieldColumn : settingsTextFieldColumn)}>
      <span {...(compact ? compactFieldText : settingsTextFieldText)}>
        {label}
      </span>
      <div
        {...(compact ? compactFieldBox : settingsTextFieldBox)}
        style={{ outlineWidth: focused ? 1 : 0, backgroundColor: focused ? 'var(--color3)' : 'var(--color2)' }}
      >
        <div {...settingsTextFieldRow}>
          <input
            ref={inputRef}
            {...input}
            className={`${(compact ? compactFieldInput : settingsTextFieldInput).className} tm-field`}
            data-testid={testID}
            value={value}
            onChange={(event) => onValueChange(event.currentTarget.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') onSubmit?.()
            }}
            aria-label={label}
            onFocus={() => setFocused(true)}
            onBlur={() => setFocused(false)}
            autoCorrect="off"
            spellCheck={false}
          />
          {hasValue ? (
            <UI.Button
              {...(compact ? compactClearButton : textFieldClearButton)}
              onClick={() => onValueChange('')}
              aria-label={`Clear ${label}`}
            >
              <XIcon size={compact ? 10 : 14} color="color10" />
            </UI.Button>
          ) : null}
        </div>
      </div>
    </div>
  )
}
