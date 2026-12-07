export function readChosenFiles(_target: EventTarget): File[] {
  return []
}

export function listenToComposerFiles(
  _target: EventTarget,
  _receive: (files: File[]) => void,
  _hover: (over: boolean) => void,
): () => void {
  return () => {}
}
