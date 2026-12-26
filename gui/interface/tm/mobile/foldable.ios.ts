import { useEffect, useState } from 'react'
import { getHinge, onHingeChange, type HingeState } from 'one'
import { rememberedFoldable, rememberFoldable } from './rememberedFoldable'

// whether the device folds. it keeps only the yes or no: the live hinge angle
// would re-render its reader at every step of a fold.
let known = rememberedFoldable()
export function useFoldable() {
  const [foldable, setFoldable] = useState(known)
  useEffect(() => {
    const read = (hinge: HingeState | null) => {
      if (known !== !!hinge) rememberFoldable(!!hinge)
      known = !!hinge
      setFoldable(known)
    }
    void getHinge().then(read)
    return onHingeChange(read)
  }, [])
  return foldable
}
