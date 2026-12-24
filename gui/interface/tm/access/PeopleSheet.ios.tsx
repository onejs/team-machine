import { style, systemColor } from 'one'
import { iOS } from 'one/ios'
import { useState, useSyncExternalStore } from 'react'
import {
  ACCESS_LEVEL_IDS,
  ACCESS_LEVELS,
  grantsFor,
  useAccessActions,
  useAccess,
  useSelfMachineId,
  type AccessInvite,
  type AccessLevel,
  type AccessPerson,
} from '~/features/tm/access/access'
import { isLive, sessionTitle } from '~/features/tm/sessionView'
import { useTeamMachineSessionsSelector } from '~/features/tm/store'
import { useProjects } from '~/features/workspace/useWorkspace'
import { shareContent } from '~/interface/platform/shareContent'
import { Alert } from '~/interface/platform/alert'
import { HostedSymbol } from '../HostedSymbol.native'
import { NativeFormSheet } from '../NativeFormSheet'

const Swift = iOS

// the item whose People sheet is open. one sheet serves every row's menu.
export type PeopleTarget = { id: string; title: string; kind: 'chat' | 'bot' | 'project' | 'everyone'; helpers: boolean }
export const EVERYONE: PeopleTarget = { id: 'everyone', title: 'People', kind: 'everyone', helpers: false }
let target: PeopleTarget | null = null
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const readTarget = () => target
const show = (next: PeopleTarget | null) => {
  target = next
  listeners.forEach((listener) => listener())
}
export const openPeopleSheet = (next: PeopleTarget) => show(next)
const closePeopleSheet = () => show(null)

const DETAILS = 'details'
const OFF = 'off'
const LEVEL_OPTIONS = [{ id: OFF, label: 'Off' }, ...ACCESS_LEVEL_IDS.map((id) => ({ id, label: ACCESS_LEVELS[id].label }))]
const SECONDARY = { foregroundStyle: systemColor.secondaryLabel } as const
const AVATAR_WIDTH = 30
const AVATAR_GAP = 12
const AVATAR = { fontSize: 28, foregroundStyle: systemColor.systemGray, frameWithWidthAndHeightAndAlignment: { width: AVATAR_WIDTH, height: AVATAR_WIDTH, alignment: 'center' } } as const
const PERSON_ROW_HEIGHT = 44
const personRow = style({ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: AVATAR_GAP })
const personRowSpacer = style({ flexGrow: 1 })

export function PeopleSheetHost() {
  const open = useSyncExternalStore(subscribe, readTarget)
  const [person, setPerson] = useState<string>()
  const state = useAccess()
  const viewing = person ? state.people.find((row) => row.id === person) : undefined
  return (
    <NativeFormSheet
      open={!!open}
      onOpenChange={(next) => {
        if (!next) {
          setPerson(undefined)
          closePeopleSheet()
        }
      }}
      title={viewing?.name ?? open?.title ?? ''}
      dismiss="done"
      closeLabel="Done"
      onBack={viewing ? () => setPerson(undefined) : undefined}
    >
      {open && viewing ? <PersonPage person={viewing} onRemoved={() => setPerson(undefined)} /> : null}
      {open && !viewing && open.kind === 'everyone' ? <EveryonePage onOpenPerson={setPerson} /> : null}
      {open && !viewing && open.kind !== 'everyone' ? <AccessPage target={open} onOpenPerson={setPerson} /> : null}
    </NativeFormSheet>
  )
}

function useInvite(target?: PeopleTarget) {
  const { invitePerson } = useAccessActions()
  return () =>
    Alert.prompt('Invite Someone New', 'Their name', [
      { text: 'Cancel', style: 'cancel' },
      {
        text: 'Invite',
        onPress: (value) => {
          const name = value?.trim()
          if (name) void invitePerson(name, target)
            .then(({ link }) => shareContent({ message: link }))
            .catch(error => Alert.alert('Could not invite', String(error)))
        },
      },
    ])
}

function Invitations({ invites }: { invites: readonly AccessInvite[] }) {
  const { match, removePerson } = useAccessActions()
  return invites.map(invite => (
    <Swift.Section key={invite.id} title={invite.choices ? `Match the number on ${invite.name}’s device` : `Invited ${invite.name}`}>
      {invite.choices?.map(number => (
        <Swift.Button key={number} label={String(number)} onPress={() => match(invite.id, number)} />
      ))}
      <Swift.Button label="Cancel invitation" buttonRole="destructive" onPress={() => removePerson(invite.id)} />
    </Swift.Section>
  ))
}

function EveryonePage({ onOpenPerson }: { onOpenPerson: (id: string) => void }) {
  const state = useAccess()
  const invite = useInvite()
  return (
    <Swift.List testID="people-sheet-everyone" listStyle="insetGrouped" style={{ flex: 1 }}>
      <Invitations invites={state.invites} />
      <Swift.Section footer="People see only the projects and chats you share with them.">
        {state.people.map((person) => {
          const shared = state.grants.filter((grant) => grant.person === person.id && grant.root === grant.target)
          return (
            <Swift.Button key={person.id} testID={`people-sheet-person-${person.id}`} onPress={() => onOpenPerson(person.id)}>
              <PersonLabel name={person.name} detail={shared.map((grant) => grant.title).join(', ') || 'Nothing shared yet'} />
            </Swift.Button>
          )
        })}
        <Swift.Button testID="people-sheet-add" label="Invite Someone New…" systemImage="person.badge.plus" onPress={invite} />
      </Swift.Section>
    </Swift.List>
  )
}

function AccessPage({ target, onOpenPerson }: { target: PeopleTarget; onOpenPerson: (id: string) => void }) {
  const state = useAccess()
  const { setAccess, setIncludeHelpers } = useAccessActions()
  const grants = grantsFor(state, target.id)
  const invites = state.invites.filter(invite =>
    target.kind === 'project' ? invite.scope === target.id : !invite.scope?.startsWith('project:')
  )
  const direct = grants.filter(grant => grant.root === target.id)
  const helpers = direct.some(grant => grant.helpers)
  const names = grants.map((grant) => state.people.find((person) => person.id === grant.person)?.name).filter(Boolean)
  const who = names.length === 1 ? names[0] : 'They'
  const writes = grants.some((grant) => grant.level === 'write')
  const note = target.kind === 'project'
    ? 'Sharing includes all current and future chats in this project. Earlier messages stay private. Starting agents is off.'
    : grants.length === 0
    ? 'Only you can see this.'
    : [
        target.helpers && !helpers ? `${who} sees everything ${target.title} says, including what it reports from its helpers. Helper chats stay hidden.` : undefined,
        writes ? `Messages go to ${target.title}, which acts with its own permissions on your accounts.` : undefined,
      ].filter(Boolean).join(' ')
  const invite = useInvite(target)
  return (
    <Swift.List testID="people-sheet" listStyle="insetGrouped" style={{ flex: 1 }}>
      <Invitations invites={invites} />
      <Swift.Section title="People" footer={target.helpers && direct.length ? undefined : note || undefined}>
        <PersonLabel name="You" detail="Owner" />
        {state.people.map((person) => {
          const grant = grants.find((row) => row.person === person.id)
          if (grant && grant.root !== target.id) {
            const root = state.grants.find(row => row.target === grant.root && row.person === grant.person)
            return <PersonLabel key={person.id} name={person.name} detail={ACCESS_LEVELS[grant.level].label + ' via ' + root?.title} />
          }
          const level = LEVEL_OPTIONS.find((option) => option.id === (grant?.level ?? OFF))!
          return (
            <Swift.Slot key={person.id} height={PERSON_ROW_HEIGHT}>
              <Swift.Menu
                testID={`people-sheet-level-${person.id}`}
                style={{ height: PERSON_ROW_HEIGHT, justifyContent: 'center' }}
                accessibilityLabel={`${person.name}, ${level.label}`}
                items={[
                  ...LEVEL_OPTIONS.map((option) => ({
                    type: 'action' as const,
                    id: option.id,
                    title: option.label,
                    ...(option === level ? { systemImage: 'checkmark' as const } : {}),
                  })),
                  { type: 'divider' as const, id: 'levels-end' },
                  { type: 'action' as const, id: DETAILS, title: `All of ${person.name.split(' ')[0]}’s Access`, systemImage: 'person.crop.circle' as const },
                ]}
                onAction={(action) => {
                  if (action === DETAILS) onOpenPerson(person.id)
                  else setAccess(person.id, target, action === OFF ? null : (action as AccessLevel))
                }}
              >
                <div {...personRow}>
                  <HostedSymbol name="person.crop.circle.fill" size={28} color={systemColor.systemGray} box={AVATAR_WIDTH} />
                  <Swift.Text text={person.name} swiftStyle={{ fontSize: 17, foregroundStyle: systemColor.label }} />
                  <div {...personRowSpacer} />
                  <Swift.Text text={level.label} swiftStyle={{ fontSize: 17, foregroundStyle: systemColor.secondaryLabel }} />
                  <HostedSymbol name="chevron.up.chevron.down" size={12} color={systemColor.tertiaryLabel} box={14} />
                </div>
              </Swift.Menu>
            </Swift.Slot>
          )
        })}
        <Swift.Button testID="people-sheet-add" label="Invite Someone New…" systemImage="person.badge.plus" onPress={invite} />
      </Swift.Section>
      {target.helpers && direct.length ? (
        <Swift.Section footer={note || undefined}>
          <Swift.Toggle label="Include helper chats" isOn={helpers} onIsOnChange={(on) => setIncludeHelpers(target.id, on)} />
        </Swift.Section>
      ) : null}
    </Swift.List>
  )
}

type Shareable = { id: string; title: string }
const sameItems = (a: readonly Shareable[], b: readonly Shareable[]) =>
  a.length === b.length && a.every((item, index) => item.id === b[index]!.id && item.title === b[index]!.title)

function PersonPage({ person, onRemoved }: { person: AccessPerson; onRemoved: () => void }) {
  const state = useAccess()
  const { removePerson, setAccess } = useAccessActions()
  const machine = useSelfMachineId()
  const { rows } = useProjects()
  const first = person.name.split(' ')[0]
  const bots = useTeamMachineSessionsSelector(
    ({ rows: sessions }) => sessions
      .filter((session) => session.agent && session.machine_id === machine && !session.parent_id && isLive(session))
      .map((session) => ({ id: session.id, title: sessionTitle(session) })),
    sameItems,
  )
  const grants = state.grants.filter((grant) => grant.person === person.id && grant.root === grant.target)
  const projects = rows
    .filter((project) => project.machine_id === machine)
    .map((project) => ({ id: `project:${project.project_id}`, title: project.name }))
  const listed = new Set([...projects, ...bots].map((item) => item.id))
  const others = grants.filter((grant) => !listed.has(grant.target)).map((grant) => ({ id: grant.target, title: grant.title }))
  const section = (title: string, items: readonly Shareable[], footer?: string) =>
    items.length ? (
      <Swift.Section title={title} footer={footer}>
        {items.map((item) => (
          <Swift.Picker
            key={item.id}
            label={item.title}
            selection={grants.find((grant) => grant.target === item.id)?.level ?? OFF}
            swiftStyle={{ pickerStyle: 'menu' }}
            onSelectionChange={(next) => {
              void setAccess(person.id, item, next === OFF ? null : (next as AccessLevel))
            }}
          >
            {LEVEL_OPTIONS.map((level) => (
              <Swift.Text key={level.id} text={level.label} swiftStyle={{ tag: level.id }} />
            ))}
          </Swift.Picker>
        ))}
      </Swift.Section>
    ) : null
  return (
    <Swift.List testID="people-sheet-person" listStyle="insetGrouped" style={{ flex: 1 }}>
      {section('Projects', projects, `${first} sees every chat in a project you share, including new ones. Earlier messages stay private.`)}
      {section('Bots', bots)}
      {section('Chats', others)}
      <Swift.Section>
        <Swift.Button
          label={`Remove ${first}`}
          buttonRole="destructive"
          onPress={() => {
            removePerson(person.id)
            onRemoved()
          }}
        />
      </Swift.Section>
    </Swift.List>
  )
}

function PersonLabel({ name, detail }: { name: string; detail?: string }) {
  return (
    <Swift.HStack spacing={AVATAR_GAP}>
      <Swift.Image systemName="person.crop.circle.fill" swiftStyle={AVATAR} />
      <Swift.VStack alignment="leading" spacing={2}>
        <Swift.Text text={name} swiftStyle={{ font: 'body', foregroundStyle: systemColor.label }} />
        {detail ? <Swift.Text text={detail} swiftStyle={{ font: 'subheadline', ...SECONDARY }} /> : null}
      </Swift.VStack>
    </Swift.HStack>
  )
}
