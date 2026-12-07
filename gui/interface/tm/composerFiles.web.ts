export function readChosenFiles(target: EventTarget): File[] {
  if (typeof HTMLInputElement === 'undefined') return []
  return target instanceof HTMLInputElement ? Array.from(target.files ?? []) : []
}

function listenToPastedFiles(target: EventTarget, receive: (files: File[]) => void): () => void {
  if (typeof ClipboardEvent === 'undefined') return () => {}
  const paste = (event: Event) => {
    if (!(event instanceof ClipboardEvent)) return
    const files = Array.from(event.clipboardData?.files ?? [])
    if (!files.length) return
    event.preventDefault()
    receive(files)
  }
  target.addEventListener('paste', paste)
  return () => target.removeEventListener('paste', paste)
}

// files pasted into or dropped on the target
export function listenToComposerFiles(
  target: EventTarget,
  receive: (files: File[]) => void,
  hover: (over: boolean) => void,
): () => void {
  const stopPaste = listenToPastedFiles(target, receive)
  const stopDrop = listenToDroppedFiles(target, receive, hover)
  return () => {
    stopPaste()
    stopDrop()
  }
}

// files dragged over the target, counting nested enters so crossing a child
// does not end the hover
function listenToDroppedFiles(
  target: EventTarget,
  receive: (files: File[]) => void,
  hover: (over: boolean) => void,
): () => void {
  if (typeof DragEvent === 'undefined') return () => {}
  let depth = 0
  const carriesFiles = (event: Event): event is DragEvent =>
    event instanceof DragEvent && !!event.dataTransfer?.types.includes('Files')
  const enter = (event: Event) => {
    if (!carriesFiles(event)) return
    depth += 1
    hover(true)
  }
  const over = (event: Event) => {
    if (!carriesFiles(event)) return
    event.preventDefault()
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy'
  }
  const leave = (event: Event) => {
    if (!carriesFiles(event)) return
    depth = Math.max(0, depth - 1)
    if (!depth) hover(false)
  }
  const drop = (event: Event) => {
    if (!carriesFiles(event)) return
    event.preventDefault()
    depth = 0
    hover(false)
    const files = Array.from(event.dataTransfer?.files ?? [])
    if (files.length) receive(files)
  }
  // a file that misses the target would otherwise open in place of the app
  const refuse = (event: Event) => {
    if (!carriesFiles(event) || event.defaultPrevented) return
    event.preventDefault()
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'none'
  }
  target.addEventListener('dragenter', enter)
  target.addEventListener('dragover', over)
  target.addEventListener('dragleave', leave)
  target.addEventListener('drop', drop)
  window.addEventListener('dragover', refuse)
  window.addEventListener('drop', refuse)
  return () => {
    target.removeEventListener('dragenter', enter)
    target.removeEventListener('dragover', over)
    target.removeEventListener('dragleave', leave)
    target.removeEventListener('drop', drop)
    window.removeEventListener('dragover', refuse)
    window.removeEventListener('drop', refuse)
  }
}
