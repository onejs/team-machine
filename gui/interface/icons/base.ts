import { CheckCircle2, Circle, CircleDot, Code, Gauge, Inbox, ListChecks, MessageCircle } from './lucide'

// every icon the app names, by what it means, drawn the same way on every
// platform. index.ios.ts and index.macos.ts beside this file swap in that
// platform's system symbol, so an icon added here works everywhere before it
// gets one.
export const Icons = {
  Chats: MessageCircle,
  Feed: Inbox,
  Dashboard: Gauge,
  Tasks: ListChecks,
  Code,
  // a checklist step: finished, under way, not started
  StepDone: CheckCircle2,
  StepActive: CircleDot,
  StepPending: Circle,
}

export type AppIconName = keyof typeof Icons
