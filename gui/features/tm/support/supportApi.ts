// the app's side of Support fulfillment; the StoreKit 2 JWS is the proof of support.
export const SUPPORT_PRODUCT_ID = 'dev.tamagui.agentbus.supporter.annual'
const SUPPORT_ORIGIN = 'https://teammachine.sh'

export type SupportDiagnostics = { app: string; os: string; daemon: string }
export type SupportBugReport = { title: string; body: string; diagnostics: SupportDiagnostics }

export async function sendSupportBugReport(jws: string, report: SupportBugReport) {
  const response = await fetch(`${SUPPORT_ORIGIN}/supporter/bug-report`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jws, ...report }),
  })
  const json = (await response.json()) as { issueUrl: string; error?: string }
  if (!response.ok) throw new Error(json.error ?? `Support request failed (${response.status})`)
  return json
}
