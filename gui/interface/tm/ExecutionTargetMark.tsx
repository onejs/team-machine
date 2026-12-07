export function ExecutionTargetMark({ size = 14, color = '#d49b24' }: { size?: number; color?: string }) {
  return (
    <svg aria-label="Remote execution" width={size} height={size} viewBox="0 0 24 24" style={{ color }}>
      <path d="M9 2v6m6-6v6M6 8h12v3a6 6 0 0 1-12 0V8Zm6 9v5" fill="none" stroke="currentColor" strokeWidth={2.4} strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  )
}
