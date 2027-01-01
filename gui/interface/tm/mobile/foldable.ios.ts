import { useEffect, useState } from 'react'
import { getHinge, onHingeChange, type HingeState, useSizeClass } from 'one'
import { rememberedFoldable, rememberFoldable } from './rememberedFoldable'

// whether the device folds. it keeps only the yes or no: the live hinge angle
// would re-render its reader at every step of a fold.
let known = rememberedFoldable()
let saved = known
export function useFoldable() {
  const [foldable, setFoldable] = useState(known)
  useEffect(() => {
    // the hinge reads null until the system first reports it, so within a launch null never
    // takes back a yes. it is still saved, which corrects a phone restored from a folding one.
    const read = (hinge: HingeState | null) => {
      if (saved !== !!hinge) rememberFoldable((saved = !!hinge))
      if (!hinge) return
      known = true
      setFoldable(true)
    }
    void getHinge().then(read)
    return onHingeChange(read)
  }, [])
  return foldable
}

export const useRegularWidth = () => useSizeClass().horizontal === 'regular'
