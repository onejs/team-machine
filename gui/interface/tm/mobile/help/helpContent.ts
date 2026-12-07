// one place for every paragraph on the Help screen, so the wording is easy to
// edit without touching layout. keep entries short: a heading plus one or two
// plain sentences describing how Team Machine works today.
export type HelpSection = {
  id: string
  title: string
  paragraphs: readonly string[]
}

export const HELP_INTRO =
  'Team Machine runs coding agents on your computers and lets you steer them from your Mac, Linux, web or iPhone app.'

export const HELP_SECTIONS: readonly HelpSection[] = [
  {
    id: 'session',
    title: 'Session',
    paragraphs: [
      'A session is one agent working in a project folder. It has its own chat, its own live terminal, and its own working tree.',
      'Sessions keep running in the background on their host machine until they finish or you stop them.',
    ],
  },
  {
    id: 'sub-agent',
    title: 'Sub-agent',
    paragraphs: [
      'A sub-agent is a session started underneath another session to take on an independent piece of work. It appears indented under its parent in the sidebar.',
    ],
  },
  {
    id: 'agent',
    title: 'Agent',
    paragraphs: [
      'An agent is a saved setup in your config folder: instructions, default model, and permissions. Default is the built-in agent with no extra instructions.',
    ],
  },
  {
    id: 'project',
    title: 'Project',
    paragraphs: [
      'A project is a folder of code on a machine, usually a Git repository. Sessions working in that folder group together under the project name.',
    ],
  },
  {
    id: 'machine',
    title: 'Machine',
    paragraphs: [
      'A machine is any Mac or Linux computer running the Team Machine daemon. Pair it once with a QR code or local setup to reach its sessions, diffs and terminals.',
    ],
  },
  {
    id: 'chat-terminal',
    title: 'Chat and terminal',
    paragraphs: [
      'Chat shows replies, tool calls and inline diffs cleanly. Terminal opens the raw interactive command line underneath whenever you want direct control.',
    ],
  },
  {
    id: 'tasks-slots',
    title: 'Tasks and slots',
    paragraphs: [
      'Tasks track work with optional dependencies between steps. Setting worker slots on a parent task starts the next ready task automatically as earlier ones finish.',
    ],
  },
  {
    id: 'inbox-shares',
    title: 'Inbox and shares',
    paragraphs: [
      'The inbox collects questions, approval cards and updates that need your decision. Shares are screenshots, videos, files or live localhost previews published by a session.',
    ],
  },
  {
    id: 'pip',
    title: 'PiP',
    paragraphs: [
      'PiP (picture in picture) keeps a live session, share or approval card floating on screen on iPhone while you check other tabs.',
    ],
  },
  {
    id: 'handoff',
    title: 'Handoff',
    paragraphs: [
      'A handoff moves work to another model or machine with a short summary, and returning to an earlier provider resumes its native thread with the turns in between.',
    ],
  },
  {
    id: 'accounts',
    title: 'Accounts and models',
    paragraphs: [
      'Accounts are your logins for providers such as Claude, Codex or Gemini. Team Machine spreads automatic launches across accounts with free headroom, while sessions you start yourself are never blocked.',
      'Sizes (sm, md, lg) pick the model tier for a launch so you do not have to name a model every time.',
    ],
  },
  {
    id: 'coordinator',
    title: 'Coordinator (optional)',
    paragraphs: [
      'If you run several project lanes at once, you can add a coordinator agent to route requests to the right lead. Most people work directly with individual sessions or one lead per project.',
    ],
  },
]
