import { Stack, style, useRouter } from 'one'
import * as UI from 'one/ui'
import { useCallback, useEffect, useState } from 'react'
import { ArrowLeft } from '~/interface/icons/lucide'
import { column, fill, row, scrollY, textSize } from '~/interface/layout'
import { navigateBack } from '~/interface/tm/mobile/navBack'

declare global {
  function __peachCall(op: 'linuxDesktopPasswords', action: 'list'): Promise<string[]>
  function __peachCall(op: 'linuxDesktopPasswords', action: 'save', name: string, password: string): Promise<boolean>
  function __peachCall(op: 'linuxDesktopPasswords', action: 'delete', name: string): Promise<boolean>
}

const route = style(column, fill, { backgroundColor: 'var(--color1)' })
const toolbar = style(row, {
  alignItems: 'center',
  minHeight: 56,
  paddingInline: 'var(--c-space-3)',
  gap: 'var(--c-space-3)',
  backgroundColor: 'var(--color2)',
})
const title = style(textSize[5], { fontWeight: '600' })
const body = style(column, {
  alignSelf: 'center',
  maxWidth: 520,
  width: '100%',
  padding: 'var(--c-space-4)',
  gap: 'var(--c-space-3)',
})
const field = style({
  height: 36,
  border: 0,
  padding: 0,
  background: 'transparent',
  fontFamily: 'var(--f-family)',
  fontSize: 14,
  color: 'var(--color)',
})
const backButton = style(row, {
  padding: 'var(--c-space-2)',
  background: 'transparent',
  border: 0,
})
const entryButton = style(backButton, {
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})
const saveButton = style(entryButton, { alignSelf: 'flex-end' })
const saveLabel = style(textSize.true, { color: 'var(--color12)' })
const disabledSaveLabel = style(textSize.true, { color: 'var(--color9)' })
const errorLabel = style(textSize.true, { color: 'var(--red10)' })
const mutedLabel = style(textSize.true, { color: 'var(--color10)' })
const savedTitle = style(textSize[4], { fontWeight: '600' })
const entryRow = style(row, {
  justifyContent: 'space-between',
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  padding: 'var(--c-space-2)',
})

export default function PasswordsRoute() {
  const router = useRouter()
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const [saved, setSaved] = useState<string[]>([])
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(true)

  const refresh = useCallback(async () => {
    const names = await __peachCall('linuxDesktopPasswords', 'list')
    setSaved([...new Set(names)].sort((a, b) => a.localeCompare(b)))
  }, [])

  useEffect(() => {
    void refresh().catch(() => setError('Could not open the desktop keyring')).finally(() => setBusy(false))
  }, [refresh])

  async function change(entry?: string) {
    if (busy || (!entry && (!name.trim() || !password))) return
    setBusy(true)
    setError('')
    try {
      if (entry) await __peachCall('linuxDesktopPasswords', 'delete', entry)
      else {
        await __peachCall('linuxDesktopPasswords', 'save', name.trim(), password)
        setName('')
        setPassword('')
      }
      await refresh()
    } catch {
      setError(entry ? 'Could not remove the password' : 'Could not save the password')
    }
    setBusy(false)
  }

  const saveEnabled = !busy && !!name.trim() && !!password
  return (
    <div {...route}>
      <Stack.Screen options={{ headerShown: false }} />
      <div {...toolbar}>
        <UI.Button {...backButton} aria-label="Back" onClick={() => navigateBack(router)}>
          <ArrowLeft size={18} />
        </UI.Button>
        <span {...title}>Passwords</span>
      </div>
      <div {...scrollY}>
        <div {...body}>
          <input
            {...field}
            aria-label="Password name"
            placeholder="Name"
            value={name}
            onChange={(event) => setName(event.currentTarget.value)}
            autoCapitalize="none"
            autoCorrect="off"
          />
          <input
            {...field}
            aria-label="Password"
            placeholder="Password"
            value={password}
            onChange={(event) => setPassword(event.currentTarget.value)}
            type="password"
          />
          <UI.Button {...saveButton} aria-label="Save password" disabled={!saveEnabled} onClick={() => void change()}>
            <span {...(saveEnabled ? saveLabel : disabledSaveLabel)}>Save</span>
          </UI.Button>
          {error ? <span {...errorLabel} role="alert">{error}</span> : null}
          <span {...savedTitle}>Saved on this desktop</span>
          <div {...column} role="list">
            {saved.map((entry) => (
              <div key={entry} {...entryRow} role="listitem">
                <span {...textSize.true}>{entry}</span>
                <UI.Button {...entryButton} aria-label={`Remove ${entry}`} disabled={busy} onClick={() => void change(entry)}>
                  <span {...errorLabel}>Remove</span>
                </UI.Button>
              </div>
            ))}
          </div>
          {!busy && !error && !saved.length ? <span {...mutedLabel}>No passwords yet</span> : null}
        </div>
      </div>
    </div>
  )
}
