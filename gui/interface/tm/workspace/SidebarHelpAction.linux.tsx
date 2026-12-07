import { useRouter } from 'one'
import * as UI from 'one/ui'
import { CircleHelp } from '~/interface/icons/lucide'
import { sidebarHeaderButton } from './sidebarBandStyle'

export function SidebarHelpAction() {
  const router = useRouter()
  return (
    <UI.Button
      {...sidebarHeaderButton}
      aria-label="Help"
      onClick={() => router.push('/help')}
    >
      <CircleHelp size={16} color="color10" />
    </UI.Button>
  )
}
