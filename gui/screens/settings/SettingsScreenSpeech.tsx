import { Loader } from '~/interface/Loader'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import { Trash2 } from '~/interface/icons/lucide'
import { deleteModel, downloadModel, isModelReady } from '~/features/voice/fluidSpeech'
import { STT_ENGINE_OPTIONS, type OnDeviceSttEngineId } from '~/interface/tm/sttTypes'
import { Row } from './SettingsScreenRows'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, lines, row, textSize } from '~/interface/layout'

const modelEditor = style(column, fill, { gap: 'var(--c-space-2)' })

const modelHeader = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const modelTitle = style(textSize[5], { color: 'var(--color12)' })

const modelDetail = style(textSize[2], { color: 'var(--color10)' })

const readyLabel = style(textSize[2], { color: 'var(--green10)', fontWeight: '700' })

const progressRow = style(row, fill, { alignItems: 'center', gap: 'var(--c-space-2-5)' })

const modelError = style(textSize[3], lines[3], { color: 'var(--red10)', fontWeight: '600' })

const downloadProgress = style(textSize[3], { color: 'var(--color10)' })

const removeModelButton = style(row, {
  height: 36,
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: { default: 'var(--color3)', active: 'var(--color5)' },
  borderColor: 'var(--color6)',
  alignItems: 'center',
  justifyContent: 'center',
  gap: 'var(--c-space-1-5)',
  borderStyle: 'solid',
  borderWidth: 'var(--hairline)',
})

const removeModelLabel = style(textSize[3], { fontWeight: '700', color: 'var(--color11)' })

const downloadButton = style(row, {
  height: 36,
  paddingLeft: 'var(--c-space-3-5)',
  paddingRight: 'var(--c-space-3-5)',
  borderRadius: 'var(--c-radius-10)',
  backgroundColor: 'var(--accent9)',
  alignItems: 'center',
  justifyContent: 'center',
  opacity: { active: '0.85' },
})

const downloadLabel = style(textSize[3], { fontWeight: '700', color: 'var(--accent12)' })

// download state for the picked on-device model. the model downloads the moment
// the user picks it (and again from the button after a failure); nothing is
// fetched for engines they never choose.
export const OnDeviceModelEditor = memo(function OnDeviceModelEditor({
  engine,
}: {
  engine: OnDeviceSttEngineId
}) {
  const option = STT_ENGINE_OPTIONS.find((item) => item.id === engine)
  const [ready, setReady] = useState<boolean | null>(null)
  const [busy, setBusy] = useState<'download' | 'delete' | null>(null)
  const [progress, setProgress] = useState(0)
  const [errorMsg, setErrorMsg] = useState('')
  const busyRef = useRef(false)

  const download = useCallback(async () => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy('download')
    setProgress(0)
    setErrorMsg('')
    try {
      await downloadModel(engine, setProgress)
      setReady(await isModelReady(engine))
    } catch (error) {
      setErrorMsg(error instanceof Error ? error.message : String(error))
    }
    busyRef.current = false
    setBusy(null)
  }, [engine])

  useEffect(() => {
    let active = true
    setReady(null)
    setErrorMsg('')
    void isModelReady(engine).then(
      (isReady) => {
        if (!active) return
        setReady(isReady)
        if (!isReady) void download()
      },
      (error: Error) => { if (active) setErrorMsg(error.message) },
    )
    return () => { active = false }
  }, [engine, download])

  const remove = useCallback(async () => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy('delete')
    setErrorMsg('')
    try {
      await deleteModel(engine)
      setReady(await isModelReady(engine))
    } catch (error) {
      setErrorMsg(error instanceof Error ? error.message : String(error))
    }
    busyRef.current = false
    setBusy(null)
  }, [engine])

  return (
    <Row>
      <div {...modelEditor}>
        <div {...modelHeader}>
          <span {...modelTitle}>
            {option?.label}
          </span>
          <span {...modelDetail}>
            {option?.sizeLabel}
          </span>
          {ready ? (
            <span {...readyLabel} data-testid={`settings-${engine}-ready`}>
              downloaded
            </span>
          ) : null}
        </div>
        <div {...modelHeader}>
          {busy ? (
            <div {...progressRow}>
              <Loader />
              <span {...downloadProgress} data-testid={`settings-${engine}-progress`}>
                {busy === 'delete'
                  ? 'deleting…'
                  : progress > 0
                    ? `Downloading ${Math.round(progress * 100)}%`
                    : 'Downloading…'}
              </span>
            </div>
          ) : ready ? (
            <UI.Button
              {...removeModelButton}
              data-testid={`settings-${engine}-delete`}
              onClick={() => void remove()}
              aria-label={`Delete ${option?.label}`}
            >
              <Trash2 size={14} color="color11" />
              <span {...removeModelLabel}>
                Delete
              </span>
            </UI.Button>
          ) : (
            <UI.Button
              {...downloadButton}
              data-testid={`settings-${engine}-download`}
              onClick={() => void download()}
              aria-label={`Download ${option?.label}`}
            >
              <span {...downloadLabel}>
                Download
              </span>
            </UI.Button>
          )}
        </div>
        {errorMsg ? (
          <span {...modelError}>
            {errorMsg}
          </span>
        ) : null}
      </div>
    </Row>
  )
})
