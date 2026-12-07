import { memo } from 'react'
import type { ReleaseNote } from '~/interface/platform/ota-whats-new'

export const OtaWhatsNewSheet = memo(function OtaWhatsNewSheet(_props: {
  notes: readonly ReleaseNote[] | null
  onClose: () => void
}) {
  return null
})
