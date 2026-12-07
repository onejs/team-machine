import { defineRule } from 'team-machine'
import type { HookScript } from 'team-machine'

interface ResumeState {
  actor: { is_human: boolean }
  session: { id: string; finished_at_ms: number | null; superseded_by: string | null }
  worktree: { exists: boolean; managed_lifecycle: string | null }
}

export const resume: HookScript<ResumeState> = ({ event: { payload } }) => {
  const { actor, session, worktree } = payload
  const lifecycle = worktree.managed_lifecycle
  if (actor.is_human) {
    return {
      decision: 'allow',
      resume: {
        allow_finished: true,
        allow_superseded: true,
        recreate_worktree: lifecycle !== null,
        fallback_to_primary: true,
      },
    }
  }
  if (session.finished_at_ms !== null) {
    return { decision: 'block', say: `Session ${session.id} is finished. A person can resume it.` }
  }
  if (session.superseded_by) {
    return { decision: 'block', say: `Resume the current session ${session.superseded_by}.` }
  }
  if (!worktree.exists || (lifecycle !== null && lifecycle !== 'active')) {
    return { decision: 'block', say: `Session ${session.id} no longer has an active workspace. A person can resume it.` }
  }
  return {
    decision: 'allow',
    resume: {
      allow_finished: false,
      allow_superseded: false,
      fallback_to_primary: false,
      recreate_worktree: false,
    },
  }
}

export default defineRule<'session-resume'>((ctx, event) => resume({ event: event as never, args: [], ctx }))
