import { UIApplication, UICornerConfiguration, UICornerRadius, type UISheetPresentationController, type UIViewController, type UIWindow } from 'one/ios/UIKit'
import { useWindowSize } from 'one'
import { useEffect } from 'react'
import { dockSheetColumn } from './dockSheetColumn'

// the space around the sheet, which lines it up with the composer beside it. UIKit keeps
// a sheet SHEET_EDGE off its container's edges by itself.
const MARGIN = 20
const BOTTOM = 21
const SHEET_EDGE = 8
// the resting sheet is a capsule this round, as the composer is
const CORNER = 23.5

type Dock = { window: UIWindow; controller: UIViewController; sheet: UISheetPresentationController }

async function findDock(restHeight: number): Promise<Dock | undefined> {
  for (const window of await (await UIApplication.shared).windows) {
    let controller = (await (await window.rootViewController)?.presentedViewController) ?? null
    while (controller) {
      const sheet = await controller.sheetPresentationController
      const rest = await (await sheet?.detents)?.[0]?.identifier
      if (sheet && rest?.includes(`height.${restHeight}`)) return { window, controller, sheet }
      controller = await controller.presentedViewController
    }
  }
}

const resize = ({ controller }: Dock, height: number) =>
  controller.setPreferredContentSize({ width: dockSheetColumn.width() - MARGIN * 2, height })

// the sheet floats over the list while its container is wider than it is and it has a width
// of its own; filling its container, it would turn solid with square bottom corners
async function dockOverColumn(dock: Dock) {
  const { window, sheet } = dock
  const container = await sheet.containerView
  const presented = await sheet.presentedView
  if (!container || !presented) return
  const { width, height } = await window.bounds
  await sheet.setPrefersPageSizing(false)
  await sheet.setPreferredPlacement('leading')
  // the first unfold measures the list while the calls below run, so follow it before reading it
  const unfollow = dockSheetColumn.subscribe(() => {
    if (dockSheetColumn.width() > 0) void resize(dock, height)
  })
  await resize(dock, height)
  await container.setFrame({ x: MARGIN - SHEET_EDGE, y: MARGIN - SHEET_EDGE, width: width - MARGIN + SHEET_EDGE, height: height - MARGIN - BOTTOM + SHEET_EDGE * 2 })
  await container.setNeedsLayout()
  // the corner by the display's own follows its curve
  await sheet.setPreferredCornerRadius(CORNER)
  await presented.setCornerConfiguration(
    UICornerConfiguration.uniformTopRadius(UICornerRadius.fixed(CORNER), UICornerRadius.containerConcentric(CORNER), UICornerRadius.fixed(CORNER)),
  )
  return unfollow
}

async function undock({ window, controller, sheet }: Dock) {
  await sheet.setPrefersPageSizing(true)
  await sheet.setPreferredPlacement('automatic')
  await sheet.setPreferredCornerRadius(null)
  await controller.setPreferredContentSize({ width: 0, height: 0 })
  const container = await sheet.containerView
  await container?.setFrame(await window.bounds)
  await container?.setNeedsLayout()
}

// one placement at a time, so a fold always ends on the newest layout
let placing = Promise.resolve()

/** docks the presented sheet over the list column while `beside`; otherwise it stays the phone's sheet */
export function useDockSheetPlacement(presented: boolean, beside: boolean, restHeight: number) {
  // a turn docks it again for the new window
  const { height } = useWindowSize()
  useEffect(() => {
    if (!presented || !beside) return
    let released = false
    let frame = 0
    let undo: (() => Promise<void>) | undefined
    // the sheet presents a few frames after it mounts
    const until = performance.now() + 3_000
    const step = (work: () => Promise<void>) => {
      placing = placing.then(work).catch((error) => console.warn('dock sheet placement failed', error))
    }
    const run = () => step(async () => {
      if (released) return
      const dock = await findDock(restHeight)
      const unfollow = dock && (await dockOverColumn(dock))
      if (unfollow) undo = () => (unfollow(), undock(dock))
      else if (released) return
      else if (performance.now() < until) frame = requestAnimationFrame(run)
      else console.warn('dock sheet not found')
    })
    run()
    return () => {
      released = true
      cancelAnimationFrame(frame)
      step(async () => undo?.())
    }
  }, [presented, beside, restHeight, height])
}
