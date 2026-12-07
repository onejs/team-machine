import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { randomID } from '~/features/tm/encryption/random'
import {
  readPendingFleetPolicies,
  reconcilePendingFleetPolicies,
  subscribePendingFleetPolicies,
  withPendingFleetPolicies,
  type PolicyDraft,
  type PolicyUpdate,
} from '~/features/tm/fleetPolicy'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'

const DEFAULT_TOPIC_PREFIX = 'Status'

export function useOwnerStatusPolicies() {
  const catalogs = useMachineConfigCatalogGlobals()
  const pending = useSyncExternalStore(
    subscribePendingFleetPolicies,
    readPendingFleetPolicies,
    readPendingFleetPolicies,
  )
  const policyCatalog = useMemo(
    () => catalogs.rows.find((row) => row.fleet_configuration?.policies),
    [catalogs.rows],
  )
  const authorityMachineId = policyCatalog?.machine_id
  const rawPolicies = policyCatalog?.fleet_configuration?.policies ?? null

  useEffect(() => {
    reconcilePendingFleetPolicies(authorityMachineId, rawPolicies)
  }, [authorityMachineId, pending, rawPolicies])

  return useMemo(() => {
    const policies = withPendingFleetPolicies(authorityMachineId, rawPolicies, pending)
    const standing = policies?.standing ?? []
    const temporary = policies?.temporary ?? []
    return {
      authorityMachineId,
      policies,
      standing,
      temporary,
      loading: catalogs.result?.type !== 'complete',
    }
  }, [authorityMachineId, catalogs.result?.type, pending, rawPolicies])
}

function resolveStatusTopic(
  requestedTopic: string,
  existingStanding: readonly PolicyUpdate[],
): string {
  const trimmed = requestedTopic.trim()
  if (trimmed) return trimmed
  const taken = new Set(existingStanding.map((item) => item.topic.trim().toLowerCase()))
  if (!taken.has(DEFAULT_TOPIC_PREFIX.toLowerCase())) {
    return DEFAULT_TOPIC_PREFIX
  }
  for (let index = 2; index < 100; index += 1) {
    const candidate = `${DEFAULT_TOPIC_PREFIX} ${index}`
    if (!taken.has(candidate.toLowerCase())) {
      return candidate
    }
  }
  return `${DEFAULT_TOPIC_PREFIX} ${Date.now()}`
}

function buildSaveStatusDraft({
  topic,
  text,
  editing,
  existingStanding,
}: {
  topic: string
  text: string
  editing?: PolicyUpdate
  existingStanding: readonly PolicyUpdate[]
}): PolicyDraft {
  const trimmedText = text.trim()
  if (editing) {
    return {
      id: randomID(),
      topic: editing.topic,
      kind: editing.kind,
      text: trimmedText,
      replaces: editing.id,
    }
  }
  return {
    id: randomID(),
    topic: resolveStatusTopic(topic, existingStanding),
    kind: 'standing',
    text: trimmedText,
  }
}

function buildRemoveStatusDraft(update: PolicyUpdate): PolicyDraft {
  return {
    id: randomID(),
    topic: update.topic,
    kind: update.kind,
    text: '',
    replaces: update.id,
    removed: true,
  }
}

function sameStatusDraft(a: PolicyDraft | null, b: Omit<PolicyDraft, 'id'>): boolean {
  return !!a
    && a.topic === b.topic
    && a.kind === b.kind
    && a.text === b.text
    && a.replaces === b.replaces
    && Boolean(a.removed) === Boolean(b.removed)
}

// the status sheet's draft: the note being edited, its label and text, and the
// save that retries with the same draft id so a repeated press cannot append twice.
export function useOwnerStatusDraft() {
  const { appendFleetPolicy } = useTeamMachineCommands()
  const { authorityMachineId, policies, standing, loading } = useOwnerStatusPolicies()
  const [editing, setEditing] = useState<PolicyUpdate | undefined>()
  const [topic, setTopic] = useState('')
  const [body, setBodyState] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  // async saves read the text as of the press, after any dictation lands
  const bodyRef = useRef('')
  const lastDraftRef = useRef<PolicyDraft | null>(null)

  const setBody = useCallback((next: string) => {
    bodyRef.current = next
    setBodyState(next)
  }, [])

  const resetDraft = useCallback((nextEditing?: PolicyUpdate) => {
    setEditing(nextEditing)
    setTopic(nextEditing?.topic ?? '')
    setBody(nextEditing?.text ?? '')
    setError('')
    lastDraftRef.current = null
  }, [setBody])

  // clears the composer immediately while the optimistic write lands;
  // restores the draft and shows the error only if the fleet rejects it.
  const submit = async (draft: PolicyDraft): Promise<boolean> => {
    if (saving || !authorityMachineId || !policies) return false
    const existing = lastDraftRef.current
    const payload = existing && sameStatusDraft(existing, draft) ? existing : draft
    const previousEditing = editing
    const previousTopic = topic
    const previousBody = bodyRef.current
    lastDraftRef.current = payload
    setSaving(true)
    setError('')
    if (!draft.removed) {
      setEditing(undefined)
      setTopic('')
      setBody('')
    } else if (editing?.id === draft.replaces) {
      setEditing(undefined)
      setTopic('')
      setBody('')
    }
    let saved = false
    try {
      await appendFleetPolicy(authorityMachineId, payload)
      lastDraftRef.current = null
      saved = true
    } catch (cause) {
      if (!draft.removed) {
        setEditing(previousEditing)
        setTopic(previousTopic)
        setBody(previousBody)
      }
      setError(cause instanceof Error ? cause.message : 'Could not save status note.')
    }
    setSaving(false)
    return saved
  }

  const save = async (): Promise<boolean> => {
    const text = bodyRef.current.trim()
    if (!text) return false
    return submit(buildSaveStatusDraft({ topic, text, editing, existingStanding: standing }))
  }

  const trimmedBody = body.trim()
  const changed = editing ? trimmedBody !== editing.text.trim() : trimmedBody.length > 0
  return {
    policies,
    standing,
    loading,
    editing,
    topic,
    setTopic,
    body,
    bodyRef,
    setBody,
    saving,
    error,
    setError,
    resetDraft,
    save,
    remove: (update: PolicyUpdate) => submit(buildRemoveStatusDraft(update)),
    canSave: !saving && changed && !!authorityMachineId && !!policies,
  }
}
