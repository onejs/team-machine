import { useEffect, useState } from 'react'
import { getHinge, onHingeChange, type HingeState, useSafeAreaInsets, useWindowSize } from 'one'
import { rememberedFoldable, rememberFoldable } from './rememberedFoldable'

// the Duo's cover display is portrait with its status bar in a column down the
// right edge. it never shows the phone's split layout, so chats open full screen from the plain list.
export function useCoverDisplay() {
  const { width, height } = useWindowSize()
  const sideInset = useSafeAreaInsets().right
  return width <= height && sideInset > 0
}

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
