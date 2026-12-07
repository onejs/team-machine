import { useCallback, useEffect, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import { deleteSecret, listSecretNames, saveSecret } from '~/features/tm/secrets/secretStore'

export function usePasswordSettings() {
  const [names, setNames] = useState<string[]>([])
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const refresh = useCallback(() => {
    void listSecretNames().then(setNames)
  }, [])
  useEffect(refresh, [refresh])
  const trimmed = name.trim()
  const canSave = !!trimmed && !!password
  const save = useCallback(async () => {
    if (!canSave) return
    try {
      await saveSecret(trimmed, password)
    } catch (error) {
      Alert.alert('Could not save the password', error instanceof Error ? error.message : String(error))
      return
    }
    setName('')
    setPassword('')
    refresh()
  }, [canSave, password, refresh, trimmed])
  const remove = useCallback(
    (entry: string) => {
      void deleteSecret(entry).then(refresh)
    },
    [refresh]
  )
  return { names, name, setName, password, setPassword, canSave, save, remove }
}
