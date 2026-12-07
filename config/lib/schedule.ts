import type { Ctx, HookEnvelope, HookReply, MaybePromise, ScriptContext, StandingScript, WatchCtx } from 'team-machine'

export const standing = (script: StandingScript, args: string[] = []) =>
  (ctx: WatchCtx) => script({ ...ctx, ctx, args })

export const scheduled = (
  script: (input: { ctx: ScriptContext; args: string[]; event: HookEnvelope }) => MaybePromise<HookReply | void>,
  args: string[] = [],
  platform?: NodeJS.Platform,
) => (ctx: Ctx, event: HookEnvelope) => {
  if (!platform || ctx.platform === platform) return script({ ctx, args, event })
}
