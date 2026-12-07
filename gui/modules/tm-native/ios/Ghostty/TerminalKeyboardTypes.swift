import UIKit

enum TerminalInputMode: Equatable {
  case typing
  case controlPad
}

enum TerminalModifierState: Equatable {
  case off
  case armed
  case locked

  var isActive: Bool { self != .off }
}

enum TerminalVirtualKey: Int {
  case escape = 0
  case tab = 1
  case shiftTab = 2
  case arrowUp = 3
  case arrowDown = 4
  case arrowLeft = 5
  case arrowRight = 6
  case home = 7
  case end = 8
  case pageUp = 9
  case pageDown = 10
  case enter = 11
  case backspace = 12
  case space = 13
  case deleteForward = 14
}

enum TerminalKeyboardStyle {
  static func makeGlassContainerView(spacing: CGFloat = 8) -> UIVisualEffectView {
    if #available(iOS 26.0, *) {
      let effect = UIGlassContainerEffect()
      effect.spacing = spacing
      let view = UIVisualEffectView(effect: effect)
      view.translatesAutoresizingMaskIntoConstraints = false
      return view
    }
    let view = UIVisualEffectView(effect: nil)
    view.translatesAutoresizingMaskIntoConstraints = false
    return view
  }

  static func makeGlassPillView(
    interactive: Bool = false,
    tint: UIColor? = nil,
    cornerRadius: CGFloat
  ) -> UIVisualEffectView {
    let effectView: UIVisualEffectView
    if #available(iOS 26.0, *) {
      let glass = UIGlassEffect(style: .regular)
      glass.isInteractive = interactive
      glass.tintColor = tint
      effectView = UIVisualEffectView(effect: glass)
    } else {
      effectView = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterial))
      if let tint {
        effectView.contentView.backgroundColor = tint
      }
      effectView.layer.borderWidth = 0.5
      effectView.layer.borderColor = UIColor.separator.withAlphaComponent(0.35).cgColor
    }
    effectView.translatesAutoresizingMaskIntoConstraints = false
    effectView.layer.cornerRadius = cornerRadius
    effectView.layer.cornerCurve = .continuous
    effectView.clipsToBounds = true
    return effectView
  }

  static func updateGlassPill(
    _ effectView: UIVisualEffectView,
    interactive: Bool,
    tint: UIColor?
  ) {
    if #available(iOS 26.0, *) {
      let glass = UIGlassEffect(style: .regular)
      glass.isInteractive = interactive
      glass.tintColor = tint
      effectView.effect = glass
    } else {
      effectView.contentView.backgroundColor = tint ?? .clear
    }
  }

  static let keyCapColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.14)
      : UIColor.white
  }

  static let keyCapHighlightColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.24)
      : UIColor(white: 0.88, alpha: 1.0)
  }

  static let secondaryKeyCapColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.08)
      : UIColor(white: 0.90, alpha: 0.95)
  }

  static let trackpadSurfaceColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.10)
      : UIColor.white
  }

  static let trackpadCenterColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.09)
      : UIColor(white: 0.0, alpha: 0.05)
  }

  static let trackpadBorderColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.10)
      : UIColor(white: 0.0, alpha: 0.08)
  }

  static let inlineKeyHighlightColor = UIColor { traits in
    traits.userInterfaceStyle == .dark
      ? UIColor(white: 1.0, alpha: 0.16)
      : UIColor(white: 0.0, alpha: 0.09)
  }

  static func applyKeyShadow(to layer: CALayer, traits: UITraitCollection) {
    if traits.userInterfaceStyle == .dark {
      layer.shadowOpacity = 0
    } else {
      layer.shadowColor = UIColor.black.cgColor
      layer.shadowOpacity = 0.12
      layer.shadowOffset = CGSize(width: 0, height: 1)
      layer.shadowRadius = 1.5
    }
  }
}

/// Button that emits once on tap confirmation (or semantic activation) and
/// auto-repeats smoothly when held, so parent pans or scrolls can cancel touches
/// before any stray keystroke reaches the terminal.
final class RepeatingKeyButton: UIButton {
  var onFire: (() -> Void)?
  var onHighlightChanged: ((Bool) -> Void)?

  private var delayTimer: Timer?
  private var repeatTimer: Timer?
  private var didRepeat = false
  private let haptic = UIImpactFeedbackGenerator(style: .light)

  override init(frame: CGRect) {
    super.init(frame: frame)
    addTarget(self, action: #selector(handleTouchDown), for: .touchDown)
    addTarget(self, action: #selector(handleTouchUpInside), for: .touchUpInside)
    addTarget(self, action: #selector(handleTouchCancel), for: [.touchUpOutside, .touchCancel, .touchDragExit])
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  deinit { stopRepeating() }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    if window == nil { stopRepeating() }
  }

  override var isHighlighted: Bool {
    didSet {
      guard oldValue != isHighlighted else { return }
      onHighlightChanged?(isHighlighted)
    }
  }

  override func accessibilityActivate() -> Bool {
    haptic.impactOccurred(intensity: 0.7)
    onFire?()
    return true
  }

  @objc private func handleTouchDown() {
    stopRepeating()
    haptic.prepare()
    delayTimer = Timer.scheduledTimer(withTimeInterval: 0.45, repeats: false) { [weak self] _ in
      guard let self, self.isTracking else { return }
      self.didRepeat = true
      self.haptic.impactOccurred(intensity: 0.7)
      self.onFire?()
      self.repeatTimer = Timer.scheduledTimer(withTimeInterval: 0.072, repeats: true) { [weak self] _ in
        guard let self, self.isTracking else {
          self?.stopRepeating()
          return
        }
        self.haptic.impactOccurred(intensity: 0.45)
        self.onFire?()
      }
    }
  }

  @objc private func handleTouchUpInside() {
    let wasRepeating = didRepeat
    stopRepeating()
    guard !wasRepeating else { return }
    haptic.impactOccurred(intensity: 0.7)
    onFire?()
  }

  @objc private func handleTouchCancel() {
    stopRepeating()
  }

  func stopRepeating() {
    delayTimer?.invalidate()
    delayTimer = nil
    repeatTimer?.invalidate()
    repeatTimer = nil
    didRepeat = false
  }
}

/// Horizontal scroll view with dynamic leading/trailing fade masks inside a pill container.
final class EdgeFadeScrollView: UIScrollView, UIScrollViewDelegate {
  private let maskLayer = CAGradientLayer()

  override init(frame: CGRect) {
    super.init(frame: frame)
    showsHorizontalScrollIndicator = false
    showsVerticalScrollIndicator = false
    alwaysBounceHorizontal = true
    alwaysBounceVertical = false
    canCancelContentTouches = true
    delaysContentTouches = true
    delegate = self

    maskLayer.startPoint = CGPoint(x: 0, y: 0.5)
    maskLayer.endPoint = CGPoint(x: 1, y: 0.5)
    layer.mask = maskLayer
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override func touchesShouldCancel(in view: UIView) -> Bool {
    if view is UIControl { return true }
    return super.touchesShouldCancel(in: view)
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    updateFadeMask()
  }

  func scrollViewDidScroll(_ scrollView: UIScrollView) {
    updateFadeMask()
  }

  private func updateFadeMask() {
    guard bounds.width > 0 else { return }
    CATransaction.begin()
    CATransaction.setDisableActions(true)
    maskLayer.frame = bounds
    let maxOffset = max(0, contentSize.width - bounds.width)
    let fadeWidth = min(18.0 / bounds.width, 0.14)
    let fadeLeading = contentOffset.x > 2
    let fadeTrailing = maxOffset > 2 && contentOffset.x < maxOffset - 2

    let clear = UIColor.clear.cgColor
    let opaque = UIColor.black.cgColor
    maskLayer.colors = [
      fadeLeading ? clear : opaque,
      opaque,
      opaque,
      fadeTrailing ? clear : opaque,
    ]
    maskLayer.locations = [
      0,
      NSNumber(value: Double(fadeWidth)),
      NSNumber(value: Double(1.0 - fadeWidth)),
      1,
    ]
    CATransaction.commit()
  }
}
