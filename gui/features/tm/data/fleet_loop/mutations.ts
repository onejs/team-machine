import { mutations, serverWhere } from 'limesync/data'
import { zql } from '../queryBuilder'

const writePermission = serverWhere('fleet_loop', () => true)

// The cloud edge owns scheduling, leases, and fencing. These controls mirror
// `edge-mutators.ts` optimistically for enabled/next_run_at_ms without touching
// lease state.
export const mutate = mutations('fleet_loop', writePermission, {
  setEnabled: async (ctx, input: { readonly loop_id: string; readonly enabled: boolean }) => {
    if (process.env.VITE_ENVIRONMENT === 'ssr') {
      throw new Error('fleet loop controls require the fleet Zero edge')
    }
    const loop = await ctx.tx.run(zql.fleet_loop.where('loop_id', input.loop_id).one())
    if (!loop) return
    const now = Date.now()
    await ctx.tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      enabled: input.enabled,
      next_run_at_ms: input.enabled ? Math.min(loop.next_run_at_ms, now) : loop.next_run_at_ms,
      updated_at_ms: now,
    })
  },
  runNow: async (ctx, input: { readonly loop_id: string }) => {
    if (process.env.VITE_ENVIRONMENT === 'ssr') {
      throw new Error('fleet loop controls require the fleet Zero edge')
    }
    const loop = await ctx.tx.run(zql.fleet_loop.where('loop_id', input.loop_id).one())
    if (!loop || !loop.enabled) return
    const now = Date.now()
    await ctx.tx.mutate.fleet_loop.update({
      loop_id: loop.loop_id,
      next_run_at_ms: now,
      updated_at_ms: now,
    })
  },
})
