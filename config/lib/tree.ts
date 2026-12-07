import type { HookReply } from 'team-machine'

// tree shape for task.create.before and task.update.before: args
// max_children=<n> refuses growing a parent past n open children, and
// group_hint=<n> (default max_children) warns past n.
export function treeShape(args: string[], parent: string, open: number, arriving: number): HookReply | undefined {
  const limits = new Map<string, number>()
  for (const arg of args) {
    const [key, value] = arg.split('=', 2)
    if ((key !== 'max_children' && key !== 'group_hint') || !value || !/^\d+$/.test(value)) {
      throw new Error(`tasks tree: unknown argument ${arg}`)
    }
    limits.set(key, Number(value))
  }
  const cap = limits.get('max_children') ?? Infinity
  const hint = limits.get('group_hint') ?? cap
  const total = open + arriving
  if (!arriving || total <= hint) return
  if (total > cap) {
    return {
      decision: 'block',
      say: `Task ${parent} would hold ${total} open tasks (cap ${cap}). Move them under one of its groups (tm task list --parent ${parent}), or create a group with tm task create <theme> --parent ${parent} and move related tasks into it with tm task update <ids> --parent <group>.`,
    }
  }
  return {
    decision: 'warn',
    say: `Task ${parent} now holds ${total} open tasks; group related ones into a themed task under it (tm task create <theme> --parent ${parent}).`,
  }
}
