// web has no on-device speech models; the settings screen hides them.
export const isModelSupported = async (_model: string) => false
export const isModelReady = async (_model: string) => false
export const downloadModel = async (_model: string, _onProgress: (fraction: number) => void) => {}
export const deleteModel = async (_model: string) => {}
export const startRecording = async (_model: string, _onPartial: (text: string) => void) => ({
  remove() {},
})
export const stopRecording = async () => ''
export const cancelRecording = async () => {}
export const transcribeFile = async (_model: string, _path: string) => ''
