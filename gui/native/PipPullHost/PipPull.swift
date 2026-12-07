import SwiftUI
import UIKit

public struct PipPull: View {
  let canSwipe: Bool
  let lockPull: Bool
  let onPull: (Double, Double, Double, Double) -> Void
  let onRelease: (Double, Double, Bool) -> Void
  let onSwipe: (Double, Double) -> Void
  let onSwipeRelease: (Double, Double, Double, Double, Bool) -> Void

  public var body: some View { PullMarker(props: self).frame(maxWidth: .infinity, maxHeight: .infinity) }
}

private struct PullMarker: UIViewRepresentable {
  let props: PipPull

  func makeUIView(context: Context) -> UIView { PullSurface() }

  func sizeThatFits(_ proposal: ProposedViewSize, uiView: UIView, context: Context) -> CGSize? {
    proposal.replacingUnspecifiedDimensions()
  }

  func updateUIView(_ view: UIView, context: Context) {
    guard let surface = view as? PullSurface else { return }
    surface.canSwipe = props.canSwipe
    surface.lockPull = props.lockPull
    surface.onPull = props.onPull
    surface.onRelease = props.onRelease
    surface.onSwipe = props.onSwipe
    surface.onSwipeRelease = props.onSwipeRelease
  }
}

@MainActor private final class PullSurface: UIView, UIGestureRecognizerDelegate {
  var canSwipe = false {
    didSet {
      if !canSwipe, swiping { finishSwipe(cancelled: true) }
    }
  }
  var lockPull = false
  var onPull: ((Double, Double, Double, Double) -> Void)?
  var onRelease: ((Double, Double, Bool) -> Void)?
  var onSwipe: ((Double, Double) -> Void)?
  var onSwipeRelease: ((Double, Double, Double, Double, Bool) -> Void)?

  private lazy var pan: UIPanGestureRecognizer = {
    let gesture = UIPanGestureRecognizer(target: self, action: #selector(track(_:)))
    gesture.delegate = self
    gesture.maximumNumberOfTouches = 1
    gesture.cancelsTouchesInView = false
    return gesture
  }()

  private lazy var swipePan: UIPanGestureRecognizer = {
    let gesture = UIPanGestureRecognizer(target: self, action: #selector(trackSwipe(_:)))
    gesture.delegate = self
    gesture.maximumNumberOfTouches = 1
    gesture.cancelsTouchesInView = true
    return gesture
  }()

  private weak var scroll: UIScrollView?
  private weak var swipeScroll: UIScrollView?
  private var pivot = CGPoint.zero
  private var boundary = CGPoint.zero
  private var previous = CGPoint.zero
  private var previousDistance: CGFloat = 0
  private var pulling = false
  private var swiping = false
  private var caughtBounce = false
  private var pin: NSKeyValueObservation?

  override init(frame: CGRect) {
    super.init(frame: frame)
    isUserInteractionEnabled = false
  }

  required init?(coder: NSCoder) { fatalError() }

  override func willMove(toWindow next: UIWindow?) {
    if next !== window {
      pan.view?.removeGestureRecognizer(pan)
      swipePan.view?.removeGestureRecognizer(swipePan)
      finish(cancelled: true)
      finishSwipe(cancelled: true)
    }
    super.willMove(toWindow: next)
  }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    if let window {
      if pan.view !== window { window.addGestureRecognizer(pan) }
      if swipePan.view !== window { window.addGestureRecognizer(swipePan) }
    }
  }

  private var distanceToTop: CGFloat {
    guard let scroll else { return 0 }
    return scroll.contentOffset.y + scroll.adjustedContentInset.top
  }

  func gestureRecognizer(_ gesture: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
    let point = touch.location(in: self)
    guard bounds.contains(point), let window, gesture.numberOfTouches == 0 else { return false }
    // a sheet can sit below the card; modal touches belong to the modal's view hierarchy.
    guard let root = window.rootViewController?.viewIfLoaded,
          let hitView = touch.view, hitView.isDescendant(of: root) else { return false }

    if gesture === swipePan {
      guard canSwipe, !pulling else { return false }
      var view: UIView? = hitView
      swipeScroll = nil
      while let current = view, current !== window {
        if current is UITextView || current is UITextField || current is UISlider { return false }
        if let candidate = current as? UIScrollView, candidate.isScrollEnabled {
          if candidate.contentSize.width + candidate.adjustedContentInset.left + candidate.adjustedContentInset.right > candidate.bounds.width + 1 {
            return false
          }
          if swipeScroll == nil { swipeScroll = candidate }
        }
        view = current.superview
      }
      return true
    }

    var view: UIView? = hitView
    scroll = nil
    while let current = view, current !== window {
      if let candidate = current as? UIScrollView, candidate.isScrollEnabled,
         candidate.alwaysBounceVertical ||
         candidate.contentSize.height + candidate.adjustedContentInset.top + candidate.adjustedContentInset.bottom > candidate.bounds.height {
        scroll = candidate
        break
      }
      view = current.superview
    }
    pivot = point
    previous = touch.location(in: window)
    previousDistance = max(0, distanceToTop)
    // a touch that catches the content mid-bounce leaves that bounce to the
    // scroll view until the content is back at rest.
    caughtBounce = distanceToTop < -0.5
    return true
  }

  override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
    guard let window else { return false }
    if gestureRecognizer === swipePan {
      guard canSwipe, !pulling else { return false }
      let v = swipePan.velocity(in: window)
      let t = swipePan.translation(in: window)
      let useVel = abs(v.x) + abs(v.y) > 2
      let dx = abs(useVel ? v.x : t.x)
      let dy = abs(useVel ? v.y : t.y)
      return dx > dy * 1.55
    }
    if gestureRecognizer === pan {
      guard !swiping else { return false }
      let v = pan.velocity(in: window)
      let t = pan.translation(in: window)
      let useVel = abs(v.x) + abs(v.y) > 2
      let vx = useVel ? v.x : t.x
      let vy = useVel ? v.y : t.y
      let dx = abs(vx)
      let dy = abs(vy)
      // close the diagonal dead zone at the top edge so pulling down slightly off-axis
      // never slips past PipPull into UIScrollView rubber-band overscroll.
      if previousDistance <= 2, vy > 0 {
        return dy > dx * 0.65
      }
      return dy > dx * 1.15
    }
    return true
  }

  func gestureRecognizer(_ gesture: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
    if gesture === pan {
      return other === scroll?.panGestureRecognizer
    }
    return false
  }

  @objc private func track(_ gesture: UIPanGestureRecognizer) {
    switch gesture.state {
    case .began, .changed:
      guard !swiping else { return }
      let point = gesture.location(in: window)
      if !pulling {
        let distance = distanceToTop
        let dy = point.y - previous.y
        if caughtBounce {
          caughtBounce = distance < 0
        } else if dy > 0, distance <= 0 || dy > previousDistance {
          // the finger carries the content to its top: the rest of the move pulls the card.
          let intoPull = max(0, dy - previousDistance)
          boundary = CGPoint(x: point.x - (point.x - previous.x) * intoPull / dy, y: point.y - intoPull)
          if let window {
            let origin = convert(CGPoint.zero, to: window)
            pivot = CGPoint(x: boundary.x - origin.x, y: boundary.y - origin.y)
          }
          pulling = true
          holdTop()
        }
        previous = point
        previousDistance = max(0, distanceToTop)
      }
      guard pulling else { return }
      let rawY = point.y - boundary.y
      if lockPull {
        onPull?(point.x - boundary.x, rawY, pivot.x, pivot.y)
      } else {
        let y = max(0, rawY)
        if y == 0 {
          // back past the boundary in the same gesture: the content scrolls again.
          pulling = false
          releaseTop()
          previous = point
          previousDistance = max(0, distanceToTop)
        }
        onPull?(y == 0 ? 0 : point.x - boundary.x, y, pivot.x, pivot.y)
      }
    case .ended, .cancelled, .failed:
      finish(cancelled: gesture.state != .ended)
    default:
      break
    }
  }

  @objc private func trackSwipe(_ gesture: UIPanGestureRecognizer) {
    switch gesture.state {
    case .began:
      swiping = true
      if let scroll = swipeScroll {
        scroll.panGestureRecognizer.isEnabled = false
        scroll.panGestureRecognizer.isEnabled = true
      }
      let t = gesture.translation(in: window)
      onSwipe?(t.x, t.y)
    case .changed:
      guard swiping else { return }
      let t = gesture.translation(in: window)
      onSwipe?(t.x, t.y)
    case .ended, .cancelled, .failed:
      finishSwipe(cancelled: gesture.state != .ended)
    default:
      break
    }
  }

  // the content's own pan stays live while the card moves, so it is held at its
  // top in both directions: it neither rubber-bands under the pulled card nor
  // scrolls while the finger carries the card back up.
  private func holdTop() {
    guard let scroll else { return }
    pinTop(scroll)
    pin = scroll.observe(\.contentOffset) { [weak self] scroll, _ in
      MainActor.assumeIsolated { self?.pinTop(scroll) }
    }
  }

  private func pinTop(_ scroll: UIScrollView) {
    let top = -scroll.adjustedContentInset.top
    if scroll.contentOffset.y != top { scroll.contentOffset.y = top }
  }

  private func releaseTop() {
    pin?.invalidate()
    pin = nil
  }

  private func finish(cancelled: Bool) {
    let velocity = pan.velocity(in: window)
    let wasPulling = pulling
    pulling = false
    caughtBounce = false
    if wasPulling, let scroll {
      // the content's pan ends in this same touch pass and may start decelerating
      // with the pull's velocity; the card owns that release, so the content stays put.
      let held = pin
      pin = nil
      DispatchQueue.main.async { [weak scroll] in
        if let scroll, scroll.isDecelerating {
          scroll.setContentOffset(CGPoint(x: scroll.contentOffset.x, y: -scroll.adjustedContentInset.top), animated: false)
        }
        held?.invalidate()
      }
    } else {
      releaseTop()
    }
    scroll = nil
    if wasPulling { onRelease?(velocity.x, velocity.y, cancelled) }
  }

  private func finishSwipe(cancelled: Bool) {
    let t = swipePan.translation(in: window)
    let v = swipePan.velocity(in: window)
    let wasSwiping = swiping
    swiping = false
    swipeScroll = nil
    if wasSwiping { onSwipeRelease?(t.x, t.y, v.x, v.y, cancelled) }
  }
}
