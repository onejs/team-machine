export function linuxNode(element: unknown) {
  return element && typeof element === 'object' && 'node' in element && typeof element.node === 'number'
    ? element.node
    : null
}
