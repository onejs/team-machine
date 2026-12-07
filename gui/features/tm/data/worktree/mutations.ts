import { mutations, serverWhere } from 'limesync/data'

const writePermission = serverWhere('worktree', () => true)

export const mutate = mutations('worktree', writePermission, {
  spawn: async (ctx, input: { operationId: string; treeId: string; bodyJson: string }) => {
    await ctx.tx.mutate.mutation_receipt.upsert({
      id: input.operationId,
      state: 'queued',
      error: null,
      result: null,
    })
  },
})
