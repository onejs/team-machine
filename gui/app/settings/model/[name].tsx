import { useParams } from 'one'
import { ModelSettings } from '~/screens/settings/ModelsSettings'

export default function ModelRoute() {
  const { name } = useParams<{ name: string }>()
  return <ModelSettings name={name ?? ''} />
}
