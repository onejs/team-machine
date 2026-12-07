// Galeria's native iOS view forces the image it wraps to `.scaleAspectFill`:
// `GaleriaView.setupImageView` calls `UIImageView.setupImageViewer(...)`, whose
// `setup(...)` sets `contentMode` from a `.contentMode` option that
// `buildImageViewerOptions()` never supplies, so it lands on the
// `.scaleAspectFill` default and sets `clipsToBounds = true`. That runs from
// `OnViewDidUpdateProps`, i.e. after every prop update, so React Native's
// `resizeMode="contain"` is overwritten and a landscape screenshot came out
// cropped to the PiP card.
//
// Size the wrapper to the box the image fits inside instead. A frame that
// already matches the image's own aspect ratio cannot crop it under either
// content mode, and the fullscreen zoom transition animates that same frame, so
// it leaves from exactly what is on screen.
export function containedImageSize(
  source: { width: number; height: number } | undefined,
  box: { width: number; height: number } | undefined
): { width: number; height: number } | undefined {
  if (!source || !box) return undefined
  if (!(source.width > 0) || !(source.height > 0)) return undefined
  if (!(box.width > 0) || !(box.height > 0)) return undefined
  const aspectRatio = source.width / source.height
  const height = Math.min(box.height, box.width / aspectRatio)
  return { width: height * aspectRatio, height }
}
