// one/game draws into a browser canvas, so native shares a model as a plain file
export function useModelPreview(_enabled: boolean): boolean {
  return false
}

export function ModelView(_: { url: string }) {
  return null
}
