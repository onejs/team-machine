import { defineRule } from 'team-machine'
export type RespawnPolicyState = {
  session_id: string
  session_state: string
  has_conversation_turns: boolean
  actor_kind: string
  speaks_for_a_person: boolean
  handoff: boolean
  before: {
    model: string | null
    model_rank: number | null
    account: string | null
    provider: string | null
  }
  after: {
    model: string | null
    model_rank: number | null
    account: string | null
    provider: string | null
    inherited_successor: boolean
  }
}

export type RespawnPolicyRequest = {
  operation: 'respawn_policy'
  confirm_model_change: boolean
  has_account_authority: boolean
}

export function decideRespawnPolicy(state: RespawnPolicyState, request: RespawnPolicyRequest) {
  if (state.speaks_for_a_person || state.handoff) {
    return { decision: 'allow' as const, reason: 'Person launches and explicit handoffs are always allowed' }
  }
  if (
    state.actor_kind === 'agent_session'
    && state.before.account !== null
    && state.after.account !== null
    && state.before.account !== state.after.account
    && (state.before.provider === null || state.after.provider === null || state.before.provider === state.after.provider)
    && state.session_state !== 'limit_wedged'
    && !request.has_account_authority
  ) {
    return {
      decision: 'deny' as const,
      reason: `changing session ${state.session_id} from account ${state.before.account} to ${state.after.account} requires --account-authority`,
    }
  }
  if (
    state.actor_kind === 'agent_session'
    && state.has_conversation_turns
    && state.before.model !== null
    && state.after.model !== null
    && state.before.model !== state.after.model
    && !state.after.inherited_successor
    && !request.confirm_model_change
  ) {
    return {
      decision: 'deny' as const,
      reason: `changing session ${state.session_id} from ${state.before.model} to ${state.after.model} requires --confirm-model-change`,
    }
  }
  return { decision: 'allow' as const, reason: 'Respawn policy allows this transition' }
}

export default defineRule<'respawn'>((ctx, request) =>
  decideRespawnPolicy(ctx.state as RespawnPolicyState, request as RespawnPolicyRequest),
)
