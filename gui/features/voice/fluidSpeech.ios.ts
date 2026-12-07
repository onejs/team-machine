import { FluidSpeech } from '../../native/FluidSpeechHost/FluidSpeech.swift'
import type { OnDeviceSttEngineId } from '~/interface/tm/sttTypes'

type Subscription = { remove(): void }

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

export const deleteModel = (model: OnDeviceSttEngineId) => FluidSpeech.deleteModel(model)

// resolves with the partial-transcript subscription, which the caller removes
// when recording ends
export async function startRecording(
  model: OnDeviceSttEngineId,
  onPartial: (text: string) => void,
): Promise<Subscription> {
  const remove = FluidSpeech.onPartial(onPartial)
  try {
    await FluidSpeech.startRecording(model)
  } catch (error) {
    remove()
    throw error
  }
  return { remove }
}

export const stopRecording = () => FluidSpeech.stopRecording()
export const cancelRecording = () => FluidSpeech.cancelRecording()
export const transcribeFile = (model: OnDeviceSttEngineId, path: string) =>
  FluidSpeech.transcribeFile(model, path)
