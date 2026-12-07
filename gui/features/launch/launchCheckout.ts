import type { WorktreeRow } from '~/features/tm/zeroSchema'
import type { WorkspaceMenuItem } from '~/interface/tm/WorkspaceMenu'

export type LaunchCheckout = {
  tree?: WorktreeRow
  defaultTree?: WorktreeRow
  trees: WorktreeRow[]
  base: string
  bases: string[]
  basesError?: string
  folder?: string
  useCurrent: () => void
  useExisting: (id: string) => void
  useFolder: (path: string) => void
  onFolderChange: (path: string) => void
  onBaseChange: (ref: string) => void
}
type CheckoutForm = {
  checkout: LaunchCheckout
  createTree?: boolean
  canCreateTree?: boolean
  machines?: { id?: string; isSelf?: boolean }[]
  selectedMachineId?: string
  onCreateTreeChange?: (next: boolean) => void
}

export function shortRef(ref: string) {
  return ref.replace(/^refs\/(heads|remotes)\//, '')
}

// where a new chat runs: the project's checkout, another worktree of it, a new
// worktree, or a folder on this machine. desktop and phone list the same choices.
export function checkoutChoices(form: CheckoutForm): WorkspaceMenuItem[] {
  const { defaultTree: current, trees } = form.checkout
  return [
    { id: 'current', title: 'This checkout', subtitle: current?.path, disabled: !current },
    ...trees.map((tree) => ({ id: tree.worktree_id, title: tree.branch || 'Existing worktree', subtitle: tree.path })),
    { id: 'new', title: 'New worktree', disabled: !form.canCreateTree || !current || current.kind === 'plain' },
    ...(form.machines?.find((item) => item.id === form.selectedMachineId)?.isSelf ? [{ id: 'folder', title: 'Choose folder' }] : []),
  ]
}

export function checkoutSelection({ checkout, createTree }: Pick<CheckoutForm, 'checkout' | 'createTree'>) {
  if (createTree) return 'new'
  if (checkout.folder !== undefined) return 'folder'
  return checkout.tree && checkout.tree.worktree_id !== checkout.defaultTree?.worktree_id ? checkout.tree.worktree_id : 'current'
}

export function chooseCheckout(form: Pick<CheckoutForm, 'checkout' | 'onCreateTreeChange'>, id: string) {
  const { checkout } = form
  if (id === 'current') checkout.useCurrent()
  else if (id === 'folder') checkout.useFolder('')
  else if (id === 'new') {
    checkout.useCurrent()
    checkout.onBaseChange(checkout.defaultTree?.branch ? `refs/heads/${checkout.defaultTree.branch}` : 'HEAD')
    form.onCreateTreeChange?.(true)
  } else checkout.useExisting(id)
}
