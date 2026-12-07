// web and desktop have their own devtools; the phone build (appFeedback.native.ts)
// sends dev menu feedback to the daemon.

export function setAppFeedbackTarget(_baseUrl: string, _token?: string, _pin?: string) {
  return () => {}
}
