export type PeopleTarget = { id: string; title: string; kind: 'chat' | 'bot' | 'project' | 'everyone'; helpers: boolean }
export function openPeopleSheet(_target: PeopleTarget) {}
export const EVERYONE: PeopleTarget = { id: 'everyone', title: 'People', kind: 'everyone', helpers: false }
export function PeopleSheetHost() {
  return null
}
