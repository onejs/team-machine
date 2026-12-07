// which of a provider's accounts may take a launch of `request.model`, and how
// strongly to prefer each. asked only for providers in `launch.runner_decide_providers`.
import { defineRule } from 'team-machine'

type AccountQuota = { account: string }

export default defineRule<'account'>((_ctx, request) => ({
  unnamed: { decision: 'allow', reason: 'no account rule' },
  accounts: Object.fromEntries(
    (request.accounts as AccountQuota[]).map(({ account }) => [account, { decision: 'allow', reason: 'no account rule' }]),
  ),
}))
