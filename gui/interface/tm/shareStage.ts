import type { ShareItem, Site, TeamMachineConnection } from '~/features/tm/types'
import { resolveSharePipOptions } from './sharePip'

// What an opened share is asked to show.
export type ShareStageRequest = {
  item: ShareItem
  site?: Site
  proxyUrl?: string
  viewUrl?: string
  browseUrl?: string
}

export function shareStageRequest({
  connection,
  sites,
  item,
}: {
  connection: TeamMachineConnection
  sites: Site[]
  item: ShareItem
}): ShareStageRequest {
  return { item, ...resolveSharePipOptions({ connection, sites, item }) }
}
