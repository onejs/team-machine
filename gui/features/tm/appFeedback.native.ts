// the One dev menu on the phone: four-finger tap opens it, and Feedback sends a
// marked screenshot with the note to the paired daemon, which keeps it for agents.

import { configureDevMenu, type DevFeedbackSubmission } from 'one'

configureDevMenu({ enabled: true })

function base64(bytes: Uint8Array) {
  let binary = ''
  for (let index = 0; index < bytes.length; index += 0x8000)
    binary += String.fromCharCode(...bytes.subarray(index, index + 0x8000))
  return btoa(binary)
}

export function setAppFeedbackTarget(baseUrl: string, token?: string, pin?: string) {
  const root = baseUrl.replace(/\/+$/, '')
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  // bearer for a direct daemon; a tunnel endpoint authenticates the pin (as device logs do)
  if (token) headers.authorization = `Bearer ${token}`
  if (pin) headers['x-team-machine-pin'] = pin
  const submitFeedback = async ({ report, screenshot }: DevFeedbackSubmission) => {
    const response = await fetch(`${root}/api/app-feedback`, {
      method: 'POST',
      headers,
      body: JSON.stringify({ report, screenshot: screenshot ? base64(screenshot) : null }),
    })
    if (!response.ok) throw new Error(`daemon refused feedback: ${response.status}`)
  }
  configureDevMenu({ submitFeedback })
  return () => configureDevMenu({ submitFeedback: undefined })
}
