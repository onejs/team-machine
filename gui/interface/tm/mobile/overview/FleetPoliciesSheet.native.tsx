import { iOS } from 'one/ios'
import { useRef, useState } from 'react'
import { randomID } from '~/features/tm/encryption/random'
import type { PolicyDraft, PolicyKind, PolicyUpdate } from '~/features/tm/fleetPolicy'
import { useTeamMachineCommands } from '~/features/tm/store'
import { useOwnerStatusPolicies } from '~/features/policy/ownerStatusModel'
import { Alert } from '~/interface/platform/alert'
import { usePipHidden } from '../../FloatingPip'
import { NativeChoice, NativeForm, NativeSection } from '~/ui/NativeChoice.ios'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { showMiniToast } from '../MiniToast'
import { RowButton } from '../next/RowButton.native'

const Swift = iOS
const accountTopic = 'Account exhaustion'
const durations = [
  { value: 'standing', label: 'Standing' },
  { value: 'temporary', label: 'Temporary' },
]
type Detail = 'New update' | 'Edit policy' | 'Temporary updates' | 'Policy history'

export function FleetPoliciesSheet({ onClose }: { onClose: () => void }) {
  const { appendFleetPolicy } = useTeamMachineCommands()
  const { authorityMachineId, policies, loading } = useOwnerStatusPolicies()
  const [detail, setDetail] = useState<Detail>()
  const [editing, setEditing] = useState<PolicyUpdate>()
  const [topic, setTopic] = useState('')
  const [kind, setKind] = useState<PolicyKind>('standing')
  const [body, setBody] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const lastDraft = useRef<PolicyDraft | null>(null)
  usePipHidden(true)

  function openEditor(update?: PolicyUpdate, suggestedTopic = '') {
    setEditing(update)
    setTopic(update?.topic ?? suggestedTopic)
    setKind(update?.kind ?? 'standing')
    setBody(update?.text ?? '')
    setError('')
    lastDraft.current = null
    setDetail(update ? 'Edit policy' : 'New update')
  }

  async function submit(change: Omit<PolicyDraft, 'id'>) {
    if (saving || !authorityMachineId || !policies) return
    const previous = lastDraft.current
    const draft = previous?.topic === change.topic && previous.kind === change.kind &&
      previous.text === change.text && previous.replaces === change.replaces && previous.removed === change.removed
      ? previous
      : { id: randomID(), ...change }
    lastDraft.current = draft
    setSaving(true)
    setError('')
    try {
      await appendFleetPolicy(authorityMachineId, draft)
      setDetail(undefined)
      showMiniToast(change.removed ? 'Policy removed' : 'Policy saved')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : change.removed ? 'Could not remove policy' : 'Could not save policy')
    }
    setSaving(false)
  }

  function confirmRemoval(update: PolicyUpdate) {
    Alert.alert('Remove policy?', 'The dated record will stay in policy history.', [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Remove', style: 'destructive', onPress: () => void submit({
        topic: update.topic, kind: update.kind, text: '', replaces: update.id, removed: true,
      }) },
    ])
  }

  const showEditor = detail === 'New update' || detail === 'Edit policy'
  const canSave = !saving && !!policies && !!topic.trim() && !!body.trim() && body.trim() !== editing?.text
  const hasAccountPolicy = policies?.standing.some(
    (update) => update.topic.toLowerCase() === accountTopic.toLowerCase(),
  )
  const temporary = policies?.temporary ?? []
  return (
    <NativeFormSheet
      open
      onOpenChange={(open) => { if (!open) onClose() }}
      title={detail ?? 'Policies'}
      closeLabel="Done"
      onBack={detail ? () => { if (!saving) setDetail(undefined) } : undefined}
      confirm={showEditor ? {
        label: saving ? 'Saving…' : 'Save',
        disabled: !canSave,
        onPress: () => void submit({
          topic: topic.trim(), kind, text: body.trim(), replaces: editing?.id,
        }),
      } : undefined}
    >
      <NativeForm>
        {!detail && policies ? (
          <>
            <NativeSection>
              <RowButton label="New policy update" symbol="plus" chevron={false} onPress={() => openEditor()} />
            </NativeSection>
            <NativeSection title="Standing policies">
              {!hasAccountPolicy ? (
                <RowButton label={accountTopic} symbol="person.crop.circle" onPress={() => openEditor(undefined, accountTopic)} />
              ) : null}
              {policies.standing.map((update) => (
                <PolicyRow key={update.id} update={update} onEdit={() => openEditor(update)} />
              ))}
            </NativeSection>
            {temporary.length ? (
              <NativeSection title="Temporary updates">
                {temporary.slice(0, 3).map((update) => (
                  <PolicyRow key={update.id} update={update} onEdit={() => openEditor(update)} />
                ))}
                {temporary.length > 3 ? (
                  <RowButton label="All temporary updates" symbol="list.bullet" onPress={() => setDetail('Temporary updates')} />
                ) : null}
              </NativeSection>
            ) : null}
            {policies.recent.length ? (
              <NativeSection>
                <RowButton label="Policy history" symbol="clock" onPress={() => setDetail('Policy history')} />
              </NativeSection>
            ) : null}
          </>
        ) : null}
        {!detail && !policies ? (
          <NativeSection>
            <Swift.Text text={loading ? 'Loading policies…' : 'Policies unavailable'} />
          </NativeSection>
        ) : null}
        {detail === 'Temporary updates' ? (
          <NativeSection>
            {temporary.map((update) => <PolicyRow key={update.id} update={update} onEdit={() => openEditor(update)} />)}
          </NativeSection>
        ) : null}
        {detail === 'Policy history' ? (
          <NativeSection>
            {policies?.recent.map((update) => <PolicyRow key={update.id} update={update} showKind />)}
          </NativeSection>
        ) : null}
        {showEditor ? (
          <>
            <NativeSection title="Topic">
              {editing ? <Swift.Text text={topic} /> : (
                <Swift.TextField
                  text={topic}
                  prompt={accountTopic}
                  onTextChange={(text) => setTopic(text.slice(0, 160))}
                  swiftStyle={{ disabled: saving }}
                />
              )}
              {!editing ? (
                <NativeChoice label="Duration" selection={kind} options={durations} onSelect={(value) => {
                  if (!saving && (value === 'standing' || value === 'temporary')) setKind(value)
                }} />
              ) : null}
            </NativeSection>
            <NativeSection title="Policy" footer={error}>
              <Swift.TextField
                text={body}
                prompt={kind === 'temporary' ? 'What to do and when it ends' : 'What agents should do'}
                onTextChange={(text) => setBody(text.slice(0, 8192))}
                axis="vertical"
                swiftStyle={{ disabled: saving, lineLimitWithClosedRange: { limit: { lower: 3, upper: 12 } } }}
              />
            </NativeSection>
            {editing ? (
              <NativeSection>
                <Swift.Button
                  label="Remove policy"
                  buttonRole="destructive"
                  swiftStyle={{ disabled: saving }}
                  onPress={() => confirmRemoval(editing)}
                />
              </NativeSection>
            ) : null}
          </>
        ) : null}
      </NativeForm>
    </NativeFormSheet>
  )
}

function PolicyRow({ update, onEdit, showKind }: {
  update: PolicyUpdate
  onEdit?: () => void
  showKind?: boolean
}) {
  const date = new Date(update.created_at_ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })
  const status = [
    showKind ? (update.kind === 'standing' ? 'Standing' : 'Temporary') : undefined,
    update.removed ? 'Removed' : update.replaces ? 'Edited' : undefined,
    date,
  ].filter(Boolean).join(', ')
  return (
    <Swift.VStack alignment="leading" spacing={4}>
      <Swift.Text text={update.topic} swiftStyle={{ font: 'headline' }} />
      {!update.removed ? <Swift.Text text={update.text} /> : null}
      <Swift.Text text={status} swiftStyle={{ font: 'footnote', foregroundColor: 'secondary' }} />
      {onEdit ? <Swift.Button label="Edit" onPress={onEdit} swiftStyle={{ buttonStyle: 'borderless' }} /> : null}
    </Swift.VStack>
  )
}
