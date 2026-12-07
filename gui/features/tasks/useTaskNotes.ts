import { useEffect, useState } from 'react'
import { TeamMachineClient, type ApiTaskNote } from '../tm/api'
import { useTeamMachineConnectionValue } from '../tm/store'

// notes live in the task log, not the Zero row: read them when the task opens or changes.
export function useTaskNotes(id: string, updatedAt: number) {
  const connection = useTeamMachineConnectionValue()
  const [loaded, setLoaded] = useState<{ id: string; notes: ApiTaskNote[] }>()
  useEffect(() => {
    if (connection.status !== 'live' || !connection.url) return
    const controller = new AbortController()
    new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
      .taskNotes(id, { signal: controller.signal })
      .then((notes) => setLoaded({ id, notes }), (cause) => {
        if (!controller.signal.aborted) console.error('task notes', cause)
      })
    return () => controller.abort()
  }, [connection.pin, connection.status, connection.token, connection.url, id, updatedAt])
  return loaded?.id === id ? loaded.notes : NO_NOTES
}

const NO_NOTES: ApiTaskNote[] = []
