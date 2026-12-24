import { createContext, useContext, type ReactNode } from 'react'
import { useTeamMachineMachineRowsSelector } from '../store'
import { useMachineConfigCatalogRow } from '~/features/workspace/useWorkspace'
import { TeamMachineClient } from '../api'
import { observeMutation, zero } from '../zeroClient'
import type { MachineRow } from '../zeroSchema'
import { ACCESS_LEVELS, type AccessEdit, type AccessGrant, type AccessLevel, type AccessState } from './levels'
export * from './levels'

const empty: AccessState = { people: [], grants: [], invites: [], revision: 0 }
const Access = createContext(empty)
const selfId = (rows: readonly MachineRow[]) => rows.find((row) => row.role === 'self')?.machine_id
export const useSelfMachineId = () => useTeamMachineMachineRowsSelector(selfId)
export function AccessProvider({ children }: { children: ReactNode }) {
  const machine = useSelfMachineId()
  const { row } = useMachineConfigCatalogRow(machine, undefined)
  return <Access.Provider value={row?.fleet_configuration?.access ?? empty}>{children}</Access.Provider>
}

export function useAccess() {
  return useContext(Access)
}

export function grantsFor(state: AccessState, target: string) {
  const grants = new Map<string, AccessGrant>()
  for (const grant of state.grants) {
    if (grant.target !== target) continue
    const previous = grants.get(grant.person)
    if (!previous || ACCESS_LEVELS[previous.level].allows.length < ACCESS_LEVELS[grant.level].allows.length) {
      grants.set(grant.person, grant)
    }
  }
  return [...grants.values()]
}

export function useAccessActions() {
  const state = useAccess()
  const change = (edit: AccessEdit) =>
    observeMutation(zero.mutate.machine.access({ revision: state.revision, edit }))
  function scopeFor(id: string) {
    if (id.startsWith('project:')) return id
    return grantsFor(state, id).find((row) => row.root === id)?.scope ?? `item:${id}`
  }
  return {
    invitePerson: (name: string, target?: { id: string }) =>
      new TeamMachineClient().invitePerson(name, target && scopeFor(target.id)),
    setAccess(person: string, target: { id: string }, level: AccessLevel | null) {
      const scope =
        grantsFor(state, target.id).find((row) => row.person === person && row.root === target.id)?.scope ??
        scopeFor(target.id)
      return change(level ? { op: 'grant', person, scope, level } : { op: 'revoke', person, scope })
    },
    setIncludeHelpers: (target: string, helpers: boolean) => change({ op: 'helpers', target, helpers }),
    removePerson: (person: string) => change({ op: 'revoke', person }),
    match: (invite: string, number: number) => change({ op: 'match', invite, number }),
  }
}
