import { containedImageSize } from './imageFit'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`IMAGE_FIT_FAIL ${message}`)
    process.exit(1)
  }
}

const box = { width: 378, height: 658 }

// a landscape image is limited by the box width and keeps its own ratio.
const landscape = containedImageSize({ width: 900, height: 600 }, box)
assert(landscape?.width === 378, 'landscape image spans the full box width')
assert(landscape?.height === 252, 'landscape image keeps its 3:2 height')

// a portrait image narrower than the box is limited by the box height instead.
const portrait = containedImageSize({ width: 300, height: 900 }, box)
assert(portrait?.height === 658, 'tall image spans the full box height')
assert(Math.abs((portrait?.width ?? 0) - 658 / 3) < 0.001, 'tall image keeps its 1:3 width')

// a portrait image wider than the box's own ratio is still limited by width.
const mildPortrait = containedImageSize({ width: 600, height: 900 }, box)
assert(mildPortrait?.width === 378, 'a 2:3 image in a narrower box is limited by width')
assert(mildPortrait?.height === 567, 'a 2:3 image keeps its height under a width limit')

// nothing is cropped either way: the fitted box never exceeds the container.
for (const source of [
  { width: 900, height: 600 },
  { width: 600, height: 900 },
  { width: 100, height: 100 },
  { width: 4000, height: 30 },
]) {
  const fit = containedImageSize(source, box)
  assert(!!fit && fit.width <= box.width + 0.001 && fit.height <= box.height + 0.001, 'fitted box stays inside the container')
  assert(
    !!fit && Math.abs(fit.width / fit.height - source.width / source.height) < 0.001,
    'fitted box keeps the source aspect ratio'
  )
}

// an image smaller than the box still scales up to fill one axis, matching what
// resizeMode="contain" would have done.
const small = containedImageSize({ width: 40, height: 40 }, box)
assert(small?.width === 378 && small?.height === 378, 'a small square scales up to the box width')

// unmeasured inputs have no fit yet.
assert(containedImageSize(undefined, box) === undefined, 'no source size means no fit')
assert(containedImageSize({ width: 900, height: 600 }, undefined) === undefined, 'no box means no fit')
assert(containedImageSize({ width: 0, height: 0 }, box) === undefined, 'a zero-sized source has no fit')
assert(containedImageSize({ width: 900, height: 600 }, { width: 0, height: 0 }) === undefined, 'a zero-sized box has no fit')

console.log(`IMAGE_FIT_PASS cases=${cases}`)
