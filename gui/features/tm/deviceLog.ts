// durable on-device diagnostics log — web/desktop stub.
//
// web and macOS have real devtools, so there
// is nothing to persist or ship home. the native build (deviceLog.native.ts) is
// where this matters: a phone that fails to reach the daemon while away from home
// keeps NO record once the in-memory ring dies with the app. that module persists
// every diagnostic event to a rolling file and uploads the backlog to the daemon
// the next time it connects (typically back on LAN), so an away-from-home failure
// is debuggable after the fact. these no-ops keep the shared call sites clean.

export type DeviceLogInputEvent = {
  tsMs: number
  name: string
  details?: unknown
}

export function recordToDeviceLog(_event: DeviceLogInputEvent): void {}
export function requestDeviceLogUpload(): void {}

export function setDeviceLogUploadTarget(_baseUrl: string, _token?: string, _pin?: string) {
  return () => {}
}

export function flushDeviceLogUploads(
  _baseUrl: string,
  _token?: string,
  _pin?: string
): Promise<void> {
  return Promise.resolve()
}
