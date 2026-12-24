import { UIApplication, type UISheetPresentationController, type UIViewController } from 'one/ios/UIKit'
import { useEffect } from 'react'

// the space around the sheet, which lines it up with the composer beside it. UIKit keeps
// a sheet SHEET_EDGE off its container's edges by itself.
const MARGIN = 20
const BOTTOM = 21
const SHEET_EDGE = 8

type Dock = { controller: UIViewController; sheet: UISheetPresentationController }

async function findDock(restHeight: number): Promise<Dock | undefined> {
  for (const window of await (await UIApplication.shared).windows) {
    let controller = (await (await window.rootViewController)?.presentedViewController) ?? null
    while (controller) {
      const sheet = await controller.sheetPresentationController
      const rest = await (await sheet?.detents)?.[0]?.identifier
      if (sheet && rest?.includes(`height.${restHeight}`)) return { controller, sheet }
      controller = await controller.presentedViewController
    }
  }
}

async function place({ controller, sheet }: Dock, column: number) {
  const container = await sheet.containerView
  const host = await container?.superview
  if (!container || !host) return
  const { width, height } = await host.bounds
  const beside = column > 0
  await sheet.setPrefersPageSizing(!beside)
  await sheet.setPreferredPlacement(beside ? 'leading' : 'automatic')
  await controller.setPreferredContentSize({ width: beside ? column - MARGIN * 2 : 0, height: beside ? height : 0 })
  await container.setFrame(beside
    ? { x: MARGIN - SHEET_EDGE, y: MARGIN - SHEET_EDGE, width: width - MARGIN + SHEET_EDGE, height: height - MARGIN - BOTTOM + SHEET_EDGE * 2 }
    : { x: 0, y: 0, width, height })
  await container.setNeedsLayout()
}

// one placement at a time, so a fold or a divider drag always ends on the newest column
let placing = Promise.resolve()
let docked = false

/** docks the presented sheet over the list column, `column` points wide; 0 leaves it the phone's sheet */
export function useDockSheetPlacement(presented: boolean, column: number, restHeight: number) {
  useEffect(() => {
    if (!presented) {
      docked = false
      return
    }
    if (column === 0 && !docked) return
    let released = false
    let frame = 0
    // the sheet presents a few frames after it mounts
    const until = performance.now() + 3_000
    const run = () => {
      placing = placing.then(async () => {
        if (released) return
        const dock = await findDock(restHeight)
        if (dock) {
          docked = column > 0
          await place(dock, column)
        } else if (released) return
        else if (performance.now() < until) frame = requestAnimationFrame(run)
        else console.warn('dock sheet not found')
      }).catch((error) => console.warn('dock sheet placement failed', error))
    }
    run()
    return () => {
      released = true
      cancelAnimationFrame(frame)
    }
  }, [presented, column, restHeight])
}
