import { Stack, useParams } from 'one'
import { scrollY } from '~/interface/layout'
import { DashboardMachine } from '~/screens/tabs/DashboardTab'

export default function MachineRoute() {
  const { id } = useParams<{ id: string }>()
  return (
    <div {...scrollY} data-testid="machine-detail-screen">
      <Stack.Screen options={{ title: '', headerTransparent: false }} />
      <DashboardMachine id={id ?? ''} />
    </div>
  )
}
