import { getBrowserLocation } from './browserLocation'

export type BrowserCloudSession = {
  readonly networkID: string
  readonly deviceID: string
  readonly enrollmentRequestID?: string
  readonly enrollmentState?: string
}

let session: BrowserCloudSession | undefined

export function setBrowserCloudSession(next: BrowserCloudSession | undefined): void {
  session = next
}

export function browserCloudOrigin(): string | undefined {
  const page = getBrowserLocation()
  if (!session || !page) return undefined
  return `${page.origin}/${session.networkID}`
}
