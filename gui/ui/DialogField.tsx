import type { ReactNode } from 'react'
import '../interface/tm/dialog.css'

// the bordered shell every dialog input rides in: the fill, hairline and focus
// ring live here and the input inside stays transparent.
export function DialogField({ children }: { children: ReactNode }) {
  return <div className="tm-dialog-field">{children}</div>
}
