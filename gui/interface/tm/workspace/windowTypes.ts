export type WorkspaceWindow =
  | { kind: 'settings' }
  | { kind: 'terminal' | 'chat' | 'share'; id: string }
