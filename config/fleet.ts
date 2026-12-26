// the shipped fleet: what a fresh install runs with. your ~/.team-machine/config/fleet.ts
// merges over this key by key.
import { defineFleet } from 'team-machine'

const grants = (scope: string, actions: string[]) => actions.map((action) => ({ action, scope }))
const operator = [
  'fleet.observe', 'account.read', 'inbox.read', 'inbox.write', 'workspace.read', 'task.read', 'task.write',
  'session.content.read', 'session.summary.read', 'session.send', 'session.control', 'session.interrupt',
  'session.spawn', 'session.stop',
]

export default defineFleet({
  providers: {
    claude: {
      adapter: 'claude',
      command: ['claude'],
      mode: 'control',
      capture_provider_raw: true,
      account_provider: 'claude',
      options: {
        effort: { type: 'enum', label: 'Effort', values: ['low', 'medium', 'high', 'xhigh', 'max'].map((value) => ({ value, label: value })) },
      },
      defaults: { model: 'claude-sonnet-5-5', effort: 'high' },
      presentation: { provider: 'claude', label: 'Claude Code', description: 'Anthropic Claude Code runner', icon: 'claude', create_session: true },
    },
    codex: {
      adapter: 'codex',
      command: ['codex'],
      mode: 'control',
      capture_provider_raw: true,
      account_provider: 'codex',
      options: {
        effort: { type: 'enum', label: 'Effort', values: ['low', 'medium', 'high', 'xhigh', 'max'].map((value) => ({ value, label: value })) },
      },
      defaults: { model: 'gpt-6.1-terra', effort: 'high' },
      presentation: { provider: 'codex', label: 'Codex', description: 'OpenAI Codex runner', icon: 'codex', create_session: true },
    },
    agy: {
      adapter: 'agy',
      execution: { kind: 'embedded', engine: 'acp' },
      command: ['agy', 'acp', '--stdio'],
      mode: 'control',
      capture_provider_raw: false,
      account_provider: 'agy',
      options: {
        effort: { type: 'enum', label: 'Reasoning', values: ['low', 'medium', 'high', 'xhigh', 'max'].map((value) => ({ value, label: value })) },
      },
      defaults: { model: 'gemini-helium', effort: 'medium' },
      presentation: { provider: 'agy', label: 'Gemini', description: 'Google Gemini runner', icon: 'agy', create_session: true },
    },
    shell: {
      adapter: 'shell',
      command: ['/bin/zsh'],
      mode: 'terminal',
      capture_provider_raw: false,
      presentation: { label: 'shell', create_session: true },
    },
  },

  transports: {
    'codex-subscription': {
      adapter: 'codex_subscription',
      credential_owner: { kind: 'local' },
      account_provider: 'codex',
      presentation: { label: 'Codex subscription', description: 'ChatGPT/Codex subscription transport owned by Team Machine' },
    },
  },

  permissions: {
    admin: { description: 'Operate sessions and the apps on this computer', grants: [...grants('network', ['fleet.observe', 'inbox.read', 'workspace.read', 'task.read', 'session.content.read']), ...grants('machine', ['account.read', 'account.write', 'automation.write', 'machine.remote_access', 'inbox.write', 'task.write', 'session.summary.read', 'session.send', 'session.control', 'session.interrupt', 'session.spawn', 'session.stop'])] },
    manager: { description: 'Lead a lane, staff worker sessions, and manage tasks', delegable_to_repository: true, grants: grants('network', [...operator, 'workspace.write']) },
    worker: { description: 'Run an agent without operator permissions', delegable_to_repository: true, grants: [] },
  },

  // each launch draws one model of its size by spare quota; a member may pin an effort (astra-high)
  sizes: {
    xs: ['claude-haiku-low', 'codex-luna-low', 'agy-helium-low'],
    sm: ['claude-haiku-medium', 'codex-luna-medium', 'agy-helium-medium'],
    md: ['claude-sonnet-high', 'codex-astra-medium', 'agy-helium-high'],
    lg: ['claude-opus-high', 'codex-astra-high', 'agy-neon-high'],
    xl: ['claude-fable-xhigh'],
  },

  settings: {
    authorization: { default_permissions: 'global:worker' },
    group_permissions: { lg: 'global:manager', xl: 'global:manager' },
    worktree: { clean_idle: '1h', trash_expire_hours: 1 },
    session: { terminal_close_grace: '1h' },
    terminal: { retention_days: 7, disk_budget_mb: 4096, auto_reap: true, unused_log_grace_ms: 300000 },
    inbox: {
      auto_open_max_age_ms: 86400000,
      share_read_grace_ms: 604800000,
      rules: [
        { match: { kind: 'alert', severity: 'critical' }, notify: 'push' },
        { match: { kind: 'question' }, notify: 'push' },
      ],
    },
    speech: { transcription_model: 'tiny.en', whisper_model_base_url: 'https://huggingface.co/ggerganov/whisper.cpp/resolve/main', language: 'en' },
  },
})
