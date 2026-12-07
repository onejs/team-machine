export type ShellSelectionActions = {
  close: (ids: readonly string[]) => Promise<boolean>
  organize: (ids: readonly string[], target: string) => Promise<boolean>
  moveToMachine: (ids: readonly string[], target: string) => Promise<boolean>
  voice: (ids: readonly string[]) => void
  machineTargets: (ids: readonly string[]) => { id: string; title: string }[]
  parentTargets: (ids: readonly string[]) => { id: string; title: string }[]
}
