import { mutations, serverWhere } from 'limesync/data'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('machine', () => true)

export const mutate = mutations('machine', writePermission, {
  setAccountStatus: async (ctx, input: {
    operationId: string
    machineId: string
    provider: string
    account: string
    paused?: boolean
    disabledAgents?: string[]
    issuedAtMs: number
  }) => {
    await ctx.tx.mutate.mutation_receipt.upsert({
      id: input.operationId,
      state: 'queued',
      error: null,
    })
    const row = await ctx.tx.run(zql.machine_account.where('machine_id', input.machineId).one())
    if (!row) return
    let changed = false
    const providers = row.providers.map((group) => {
      if (group.provider !== input.provider) return group
      const accounts = group.accounts.map((entry) => {
        if (entry.account !== input.account) return entry
        changed = true
        return {
          ...entry,
          ...(input.paused !== undefined ? { status: input.paused ? 'paused' : 'unknown' } : {}),
          ...(input.disabledAgents !== undefined ? { disabled_agents: [...input.disabledAgents] } : {}),
        }
      })
      return { ...group, accounts }
    })
    if (changed) {
      await ctx.tx.mutate.machine_account.update({ machine_id: input.machineId, providers })
    }
  },
})
