type PerfEmit = (name: string, details: Record<string, unknown>) => void

export const performanceRecordingAvailable = false

export function usePerformanceRecording() {
  return false
}

export function setPerformanceRecording(_enabled: boolean) {}

export function installRollingProfiler(_emit: PerfEmit, _setLagSampling: (enabled: boolean) => void) {}
