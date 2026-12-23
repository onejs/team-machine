import { One } from 'one'
import { FluidSpeech } from '../../native/FluidSpeechHost/FluidSpeech.swift'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import type { OnDeviceSttEngineId } from '~/interface/tm/sttTypes'

// ios prepares a model again after every app update and keeps the copy the last version made, 2.4 GB each time.
// this has to finish before anything opens a model.
const preparedKey = `${One.AppInfo.applicationId}:voiceModelPreparedBy`
const oldPreparationCleared = (async () => {
  const version = `${One.AppInfo.version} (${One.AppInfo.build})`
  if (One.Storage.getItem(preparedKey) === version) return
  const { Directory, Paths } = One.FileSystem
  const prepared = new Directory(Paths.cache, One.AppInfo.applicationId ?? '', 'com.apple.e5rt.e5bundlecache')
  if (prepared.exists) await One.FileSystem.delete(prepared.uri)
  One.Storage.setItem(preparedKey, version)
})().catch((error: unknown) => recordDiagnosticEvent('voice.cache_clear_failed', { error: String(error) }))

export const loadModel = async (model: OnDeviceSttEngineId) => {
  await oldPreparationCleared
  await FluidSpeech.loadModel(model)
}

export const isModelSupported = FluidSpeech.isSupported
export const isModelReady = FluidSpeech.isModelReady

export async function downloadModel(
  model: OnDeviceSttEngineId,
  onProgress: (fraction: number) => void,
) {
  const remove = FluidSpeech.onDownloadProgress((id, fraction) => {
    if (id === model) onProgress(fraction)
  })
  try {
    await FluidSpeech.downloadModel(model)
  } finally {
    remove()
  }
}

export async function deleteModel(model: OnDeviceSttEngineId) {
  await FluidSpeech.deleteModel(model)
  // the next launch frees what ios prepared for it.
  One.Storage.removeItem(preparedKey)
}

// the native recorder is one per app. each start waits for the start before it
// and replaces whatever that left recording, and a replaced recording's handle no
// longer reaches native, so a late teardown from an abandoned start cannot end the
// recording that replaced it.
let newest = 0
let detachLive: (() => boolean) | null = null
let previousStart: Promise<unknown> = oldPreparationCleared

export function startRecording(model: OnDeviceSttEngineId, onPartial: (text: string) => void) {
  const id = ++newest
  const started = previousStart.then(async () => {
    if (id !== newest) throw new Error('A newer voice start replaced this one.')
    if (detachLive?.()) await FluidSpeech.cancelRecording()
    const remove = FluidSpeech.onPartial(onPartial)
    let live = true
    const detach = () => {
      if (!live) return false
      live = false
      remove()
      if (detachLive === detach) detachLive = null
      return true
    }
    try {
      const loaded = await FluidSpeech.startRecording(model)
      detachLive = detach
      return {
        loaded,
        stop: () => (detach() ? FluidSpeech.stopRecording() : Promise.resolve('')),
        cancel: async () => {
          if (detach()) await FluidSpeech.cancelRecording()
        },
      }
    } catch (error) {
      detach()
      throw error
    }
  })
  previousStart = started.catch(() => {})
  return started
}

export const transcribeFile = async (model: OnDeviceSttEngineId, path: string) => {
  await oldPreparationCleared
  return FluidSpeech.transcribeFile(model, path)
}
