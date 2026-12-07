import { defineRule } from 'team-machine'
import { authorize } from './task-update'

export default defineRule<'task-slots'>((ctx, event) => authorize({ event: event as never, args: [], ctx }))
