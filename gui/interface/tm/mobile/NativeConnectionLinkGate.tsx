import { memo, type ReactNode } from 'react'

export const NativeConnectionLinkGate = memo(function NativeConnectionLinkGate({
  children,
}: {
  children: ReactNode
}) {
  return <>{children}</>
})
