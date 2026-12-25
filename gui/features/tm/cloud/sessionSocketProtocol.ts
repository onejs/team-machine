// conversation grants carry reads only; terminal grants keep their existing
// frame boundary, including when a caller sends a conversation subscribe.
// keep the frame categories aligned with stream_remote_conversation in serve.rs.
export function isSessionSocketFrame(type: string, conversation: boolean): boolean {
  if (!conversation) return type.startsWith('term.')
  return type.startsWith('activity.') || type.startsWith('turn.') ||
    type === 'session.state' || type === 'session.identity' ||
    type === 'summary_chunk' || type === 'event' || type === 'notice' || type === 'thinking'
}
