// the demo's shared 3D model: a desk setup built from boxes and written as a
// glTF binary, so the demo exercises the same path as a model an agent shares

type Box = { at: [number, number, number]; size: [number, number, number]; rgb: [number, number, number] }

const wood: Box['rgb'] = [0.42, 0.24, 0.12]
const steel: Box['rgb'] = [0.22, 0.23, 0.25]
const screen: Box['rgb'] = [0.05, 0.12, 0.3]
const shell: Box['rgb'] = [0.04, 0.04, 0.05]

const boxes: Box[] = [
  { at: [0, 0.74, 0], size: [1.6, 0.04, 0.75], rgb: wood },
  ...[-0.74, 0.74].flatMap((x): Box[] =>
    [-0.32, 0.32].map((z) => ({ at: [x, 0.36, z], size: [0.05, 0.72, 0.05], rgb: steel })),
  ),
  ...[-0.33, 0.33].flatMap((x): Box[] => [
    { at: [x, 1.08, -0.18], size: [0.6, 0.36, 0.03], rgb: shell },
    { at: [x, 1.08, -0.163], size: [0.56, 0.32, 0.005], rgb: screen },
    { at: [x, 0.84, -0.2], size: [0.05, 0.16, 0.05], rgb: steel },
    { at: [x, 0.765, -0.2], size: [0.2, 0.01, 0.14], rgb: steel },
  ]),
  { at: [0, 0.77, 0.12], size: [0.46, 0.015, 0.15], rgb: [0.75, 0.75, 0.73] },
  { at: [0.36, 0.765, 0.13], size: [0.07, 0.01, 0.11], rgb: [0.75, 0.75, 0.73] },
  { at: [1.05, 0.4, 0], size: [0.24, 0.8, 0.5], rgb: shell },
  ...[0.2, 0.32, 0.44, 0.56, 0.68].map((y): Box => ({ at: [1.05, y, 0.252], size: [0.18, 0.012, 0.005], rgb: [0.1, 0.7, 0.35] })),
]

const faces: { normal: [number, number, number]; corners: [number, number, number][] }[] = [
  { normal: [1, 0, 0], corners: [[1, -1, 1], [1, -1, -1], [1, 1, -1], [1, 1, 1]] },
  { normal: [-1, 0, 0], corners: [[-1, -1, -1], [-1, -1, 1], [-1, 1, 1], [-1, 1, -1]] },
  { normal: [0, 1, 0], corners: [[-1, 1, 1], [1, 1, 1], [1, 1, -1], [-1, 1, -1]] },
  { normal: [0, -1, 0], corners: [[-1, -1, -1], [1, -1, -1], [1, -1, 1], [-1, -1, 1]] },
  { normal: [0, 0, 1], corners: [[-1, -1, 1], [1, -1, 1], [1, 1, 1], [-1, 1, 1]] },
  { normal: [0, 0, -1], corners: [[1, -1, -1], [-1, -1, -1], [-1, 1, -1], [1, 1, -1]] },
]

function glb(): Uint8Array {
  const positions: number[] = []
  const normals: number[] = []
  const colors: number[] = []
  const indices: number[] = []
  for (const { at, size, rgb } of boxes)
    for (const { normal, corners } of faces) {
      const base = positions.length / 3
      for (const corner of corners) {
        positions.push(...corner.map((c, axis) => at[axis] + (c * size[axis]) / 2))
        normals.push(...normal)
        colors.push(...rgb)
      }
      indices.push(base, base + 1, base + 2, base, base + 2, base + 3)
    }
  const count = positions.length / 3
  const min = [0, 1, 2].map((axis) => Math.min(...positions.filter((_, i) => i % 3 === axis)))
  const max = [0, 1, 2].map((axis) => Math.max(...positions.filter((_, i) => i % 3 === axis)))
  const views = [new Float32Array(positions), new Float32Array(normals), new Float32Array(colors), new Uint32Array(indices)]
  let offset = 0
  const bufferViews = views.map((view) => {
    const entry = { buffer: 0, byteOffset: offset, byteLength: view.byteLength }
    offset += view.byteLength
    return entry
  })
  const json = new TextEncoder().encode(
    JSON.stringify({
      asset: { version: '2.0' },
      scene: 0,
      scenes: [{ nodes: [0] }],
      nodes: [{ mesh: 0 }],
      meshes: [{ primitives: [{ attributes: { POSITION: 0, NORMAL: 1, COLOR_0: 2 }, indices: 3 }] }],
      buffers: [{ byteLength: offset }],
      bufferViews,
      accessors: [
        { bufferView: 0, componentType: 5126, count, type: 'VEC3', min, max },
        { bufferView: 1, componentType: 5126, count, type: 'VEC3' },
        { bufferView: 2, componentType: 5126, count, type: 'VEC3' },
        { bufferView: 3, componentType: 5125, count: indices.length, type: 'SCALAR' },
      ],
    }),
  )
  const jsonLength = Math.ceil(json.length / 4) * 4
  const out = new Uint8Array(12 + 8 + jsonLength + 8 + offset)
  const header = new DataView(out.buffer)
  header.setUint32(0, 0x46546c67, true)
  header.setUint32(4, 2, true)
  header.setUint32(8, out.length, true)
  header.setUint32(12, jsonLength, true)
  header.setUint32(16, 0x4e4f534a, true)
  out.fill(0x20, 20, 20 + jsonLength)
  out.set(json, 20)
  header.setUint32(20 + jsonLength, offset, true)
  header.setUint32(24 + jsonLength, 0x004e4942, true)
  let at = 28 + jsonLength
  for (const view of views) {
    out.set(new Uint8Array(view.buffer), at)
    at += view.byteLength
  }
  return out
}

let url: string | undefined

export function fixtureModelUrl() {
  url ??= `data:model/gltf-binary;base64,${btoa(Array.from(glb(), (byte) => String.fromCharCode(byte)).join(''))}`
  return url
}
