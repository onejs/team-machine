import { style, useIsFocused, useParams, useRouter, useSafeAreaInsets } from 'one'
import { useEffect } from 'react'
import { useTeamMachineCommands } from '~/features/tm/store'
import { column, fill } from '~/interface/layout'
import { ChatPane } from '~/interface/tm/workspace/chats/ChatPane'

const screen = style(column, fill, { backgroundColor: 'var(--color1)' })

export default function AndroidSessionChatRoute() {
  const { id } = useParams<{ id: string }>()
  const router = useRouter()
  const focused = useIsFocused()
  const { top, bottom } = useSafeAreaInsets()
  const { setSelectedSessionId } = useTeamMachineCommands()

  useEffect(() => {
    if (!focused || !id) return
    setSelectedSessionId(id)
    return () => setSelectedSessionId()
  }, [focused, id, setSelectedSessionId])

  if (!id) return null

  return (
    <div {...screen} style={{ paddingTop: top, paddingBottom: bottom }}>
      <ChatPane sessionId={id} onBack={() => router.back()} />
    </div>
  )
}
