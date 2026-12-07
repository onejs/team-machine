import { One } from 'one'
import { flushUiState, uiState } from '~/interface/tm/uiState'
import { requestDeviceLogUpload } from './deviceLog'

type PerfEmit = (name: string, details: Record<string, unknown>) => void

const internalTelemetry = import.meta.env.VITE_TM_PROFILE_TELEMETRY === '1'
const recording = uiState(
  'performanceRecording',
  internalTelemetry,
  (value): value is boolean => typeof value === 'boolean',
)
export const performanceRecordingAvailable = One.platform === 'ios' &&
  typeof One.Profiler?.takeTelemetrySnapshot === 'function'
export const usePerformanceRecording = recording.use

let reconcileRecording: (() => void) | undefined

export function setPerformanceRecording(enabled: boolean) {
  recording.set(enabled)
  reconcileRecording?.()
  void flushUiState().catch(() => {})
}

export function installRollingProfiler(emit: PerfEmit, setLagSampling: (enabled: boolean) => void) {
  if (!performanceRecordingAvailable) return
  const rollingOptions = { telemetry: true, sampleJs: true }
  let stopRecording: (() => void) | undefined
  let profileLaunch = internalTelemetry && import.meta.env.VITE_TM_PROFILE_LAUNCH === '1'

  function startRecording() {
    let timer: ReturnType<typeof setTimeout>
    let ended = false
    let ownsProfiler = false

    const collect = async () => {
      try {
        const snapshot = await One.Profiler.takeTelemetrySnapshot()
        if (ended) return
        if (snapshot) {
          emit('perf.one_profiler', snapshot)
          requestDeviceLogUpload()
        } else {
          ownsProfiler = One.Profiler.start(rollingOptions)
        }
      } catch {
        // a failed sample does not stop the recording
      } finally {
        if (!ended) timer = setTimeout(collect, 15_000)
      }
    }
    const startRolling = () => {
      ownsProfiler = One.Profiler.start(rollingOptions)
      timer = setTimeout(collect, 15_000)
    }
    const stop = () => {
      ended = true
      clearTimeout(timer)
      if (ownsProfiler) One.Profiler.stop()
    }
    if (profileLaunch) {
      profileLaunch = false
      const { Directory, Paths } = One.FileSystem
      const root = new Directory(Paths.document, 'team-machine-launch-profile')
      const capture = new Directory(root, String(Date.now()))
      const outputDir = decodeURIComponent(capture.uri.replace(/^file:\/\//, ''))
      ownsProfiler = One.Profiler.start({ durationMs: 10_000, outputDir, prefix: 'launch' })
      if (ownsProfiler) {
        emit('perf.launch_profile', { capture: capture.name })
        requestDeviceLogUpload()
        timer = setTimeout(() => {
          startRolling()
          if (!new One.FileSystem.File(capture, 'launch.summary.json').exists) return
          void One.FileSystem.readDirectory(root.uri).then((entries) => Promise.all(
            entries
              .filter((entry) => entry.isDirectory && entry.name !== capture.name && /^\d{13}$/.test(entry.name))
              .map((entry) => One.FileSystem.delete(entry.uri)),
          )).catch(console.error)
        }, 10_500)
        return stop
      }
    }
    startRolling()
    return stop
  }

  reconcileRecording = () => {
    const active = recording.get() && (internalTelemetry || One.AppState.current() === 'active')
    setLagSampling(active)
    if (active) {
      stopRecording ??= startRecording()
    } else {
      stopRecording?.()
      stopRecording = undefined
    }
  }
  if (!internalTelemetry) One.AppState.subscribe(reconcileRecording)
  reconcileRecording()
}
