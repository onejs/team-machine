import UIKit

/// Native iOS 26 Liquid Glass keyboard action bar docked above the software keyboard
/// and the Terminal Control Pad.
///
/// Layout:
/// - Leading circular glass button: toggles Typing (QWERTY) <-> Control Pad mode
/// - Center Liquid Glass capsule: scrollable terminal keys (Esc, Tab, sticky/locked Ctrl & Opt,
///   hold-repeat arrows, 1-tap Ctrl chords, quick coding symbols, Home/End/PgUp/PgDn, Paste)
/// - Trailing circular glass button: always-visible dismiss keyboard button
final class TerminalAccessoryView: UIInputView {
  var onSendText: ((String) -> Void)?
  var onSendVirtualKey: ((TerminalVirtualKey) -> Void)?
  var onSendControlChord: ((Character) -> Void)?
  var onPaste: (() -> Void)?
  var onModifierChange: ((TerminalModifierState, TerminalModifierState) -> Void)?
  var onToggleInputMode: (() -> Void)?
  var onDismiss: (() -> Void)?

  private var ctrlState: TerminalModifierState = .off
  private var altState: TerminalModifierState = .off
  private var inputMode: TerminalInputMode = .typing
  private var lastCtrlTap: CFTimeInterval = 0
  private var lastAltTap: CFTimeInterval = 0

  private let doubleTapLockWindow: CFTimeInterval = 0.45
  private let hapticLight = UIImpactFeedbackGenerator(style: .light)
  private let hapticMedium = UIImpactFeedbackGenerator(style: .medium)
  private let hapticRigid = UIImpactFeedbackGenerator(style: .rigid)

  private var modePill: UIVisualEffectView!
  private var modeButton: UIButton!
  private var ctrlButton: ModifierKeyButton!
  private var altButton: ModifierKeyButton!

  init() {
    super.init(frame: CGRect(x: 0, y: 0, width: 390, height: 52), inputViewStyle: .default)
    allowsSelfSizing = true
    autoresizingMask = [.flexibleWidth]
    backgroundColor = .clear
    isOpaque = false
    setupViews()
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override var intrinsicContentSize: CGSize {
    CGSize(width: UIView.noIntrinsicMetric, height: 52)
  }

  private func setupViews() {
    let glassContainer = TerminalKeyboardStyle.makeGlassContainerView(spacing: 8)
    addSubview(glassContainer)

    NSLayoutConstraint.activate([
      glassContainer.topAnchor.constraint(equalTo: topAnchor, constant: 5),
      glassContainer.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -5),
      glassContainer.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor, constant: 12),
      glassContainer.trailingAnchor.constraint(equalTo: safeAreaLayoutGuide.trailingAnchor, constant: -12),
      glassContainer.heightAnchor.constraint(equalToConstant: 42),
    ])

    let root = glassContainer.contentView

    // Leading circular glass toggle: Typing <-> Control Pad
    let modePill = TerminalKeyboardStyle.makeGlassPillView(interactive: true, tint: nil, cornerRadius: 21)
    self.modePill = modePill
    root.addSubview(modePill)

    let modeBtn = UIButton(type: .system)
    modeBtn.translatesAutoresizingMaskIntoConstraints = false
    modeBtn.addTarget(self, action: #selector(modeToggleTapped), for: .touchUpInside)
    modeBtn.accessibilityIdentifier = "TerminalBar-ModeToggle"
    modeBtn.accessibilityLabel = "Control pad"
    modeBtn.accessibilityValue = "Typing"
    modePill.contentView.addSubview(modeBtn)
    self.modeButton = modeBtn
    updateModeButtonAppearance()

    // Center Liquid Glass capsule with edge-fading scrollable keys
    let centerPill = TerminalKeyboardStyle.makeGlassPillView(interactive: false, tint: nil, cornerRadius: 21)
    root.addSubview(centerPill)

    let scrollView = EdgeFadeScrollView()
    scrollView.translatesAutoresizingMaskIntoConstraints = false
    centerPill.contentView.addSubview(scrollView)

    let stack = UIStackView()
    stack.axis = .horizontal
    stack.spacing = 2
    stack.alignment = .center
    stack.translatesAutoresizingMaskIntoConstraints = false
    scrollView.addSubview(stack)

    // Trailing circular glass button: Dismiss keyboard
    let dismissPill = TerminalKeyboardStyle.makeGlassPillView(interactive: true, tint: nil, cornerRadius: 21)
    root.addSubview(dismissPill)

    let dismissBtn = UIButton(type: .system)
    dismissBtn.translatesAutoresizingMaskIntoConstraints = false
    dismissBtn.setImage(
      UIImage(systemName: "keyboard.chevron.compact.down")?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 15, weight: .medium)
      ),
      for: .normal
    )
    dismissBtn.tintColor = .label
    dismissBtn.addTarget(self, action: #selector(dismissTapped), for: .touchUpInside)
    dismissBtn.accessibilityIdentifier = "TerminalBar-Dismiss"
    dismissBtn.accessibilityLabel = "Dismiss keyboard"
    dismissPill.contentView.addSubview(dismissBtn)

    NSLayoutConstraint.activate([
      modePill.leadingAnchor.constraint(equalTo: root.leadingAnchor),
      modePill.topAnchor.constraint(equalTo: root.topAnchor),
      modePill.bottomAnchor.constraint(equalTo: root.bottomAnchor),
      modePill.widthAnchor.constraint(equalToConstant: 42),

      modeBtn.topAnchor.constraint(equalTo: modePill.contentView.topAnchor),
      modeBtn.bottomAnchor.constraint(equalTo: modePill.contentView.bottomAnchor),
      modeBtn.leadingAnchor.constraint(equalTo: modePill.contentView.leadingAnchor),
      modeBtn.trailingAnchor.constraint(equalTo: modePill.contentView.trailingAnchor),

      dismissPill.trailingAnchor.constraint(equalTo: root.trailingAnchor),
      dismissPill.topAnchor.constraint(equalTo: root.topAnchor),
      dismissPill.bottomAnchor.constraint(equalTo: root.bottomAnchor),
      dismissPill.widthAnchor.constraint(equalToConstant: 42),

      dismissBtn.topAnchor.constraint(equalTo: dismissPill.contentView.topAnchor),
      dismissBtn.bottomAnchor.constraint(equalTo: dismissPill.contentView.bottomAnchor),
      dismissBtn.leadingAnchor.constraint(equalTo: dismissPill.contentView.leadingAnchor),
      dismissBtn.trailingAnchor.constraint(equalTo: dismissPill.contentView.trailingAnchor),

      centerPill.leadingAnchor.constraint(equalTo: modePill.trailingAnchor, constant: 8),
      centerPill.trailingAnchor.constraint(equalTo: dismissPill.leadingAnchor, constant: -8),
      centerPill.topAnchor.constraint(equalTo: root.topAnchor),
      centerPill.bottomAnchor.constraint(equalTo: root.bottomAnchor),

      scrollView.topAnchor.constraint(equalTo: centerPill.contentView.topAnchor),
      scrollView.bottomAnchor.constraint(equalTo: centerPill.contentView.bottomAnchor),
      scrollView.leadingAnchor.constraint(equalTo: centerPill.contentView.leadingAnchor),
      scrollView.trailingAnchor.constraint(equalTo: centerPill.contentView.trailingAnchor),

      stack.topAnchor.constraint(equalTo: scrollView.contentLayoutGuide.topAnchor),
      stack.bottomAnchor.constraint(equalTo: scrollView.contentLayoutGuide.bottomAnchor),
      stack.leadingAnchor.constraint(equalTo: scrollView.contentLayoutGuide.leadingAnchor, constant: 4),
      stack.trailingAnchor.constraint(equalTo: scrollView.contentLayoutGuide.trailingAnchor, constant: -4),
      stack.heightAnchor.constraint(equalTo: scrollView.frameLayoutGuide.heightAnchor),
    ])

    // Primary keys (fit cleanly inside the center capsule on iPhone without scrolling)
    stack.addArrangedSubview(makeTextKey(
      title: "Esc",
      width: 34,
      id: "TerminalBar-Esc",
      label: "Escape"
    ) { [weak self] in self?.onSendVirtualKey?(.escape) })

    let tabKey = makeTextKey(
      title: "Tab",
      width: 34,
      id: "TerminalBar-Tab",
      label: "Tab"
    ) { [weak self] in self?.onSendVirtualKey?(.tab) }
    let shiftTabLongPress = UILongPressGestureRecognizer(target: self, action: #selector(tabLongPressed(_:)))
    shiftTabLongPress.minimumPressDuration = 0.50
    tabKey.addGestureRecognizer(shiftTabLongPress)
    tabKey.accessibilityHint = "Hold to send Shift+Tab"
    stack.addArrangedSubview(tabKey)

    let ctrl = ModifierKeyButton(title: "Ctrl", width: 37, id: "TerminalBar-Ctrl", name: "Control")
    ctrl.addTarget(self, action: #selector(ctrlTapped), for: .touchUpInside)
    let ctrlHold = UILongPressGestureRecognizer(target: self, action: #selector(ctrlLongPressed(_:)))
    ctrlHold.minimumPressDuration = 0.50
    ctrl.addGestureRecognizer(ctrlHold)
    self.ctrlButton = ctrl
    stack.addArrangedSubview(ctrl)

    let alt = ModifierKeyButton(title: "Opt", width: 35, id: "TerminalBar-Opt", name: "Option")
    alt.addTarget(self, action: #selector(altTapped), for: .touchUpInside)
    let altHold = UILongPressGestureRecognizer(target: self, action: #selector(altLongPressed(_:)))
    altHold.minimumPressDuration = 0.50
    alt.addGestureRecognizer(altHold)
    self.altButton = alt
    stack.addArrangedSubview(alt)

    stack.addArrangedSubview(makeArrowKey(symbol: "arrow.up", key: .arrowUp, id: "TerminalBar-Up", label: "Up arrow"))
    stack.addArrangedSubview(makeArrowKey(symbol: "arrow.down", key: .arrowDown, id: "TerminalBar-Down", label: "Down arrow"))
    stack.addArrangedSubview(makeArrowKey(symbol: "arrow.left", key: .arrowLeft, id: "TerminalBar-Left", label: "Left arrow"))
    stack.addArrangedSubview(makeArrowKey(symbol: "arrow.right", key: .arrowRight, id: "TerminalBar-Right", label: "Right arrow"))

    stack.addArrangedSubview(makeSeparator())

    // One-tap terminal chords
    stack.addArrangedSubview(makeTextKey(
      title: "^C",
      width: 34,
      id: "TerminalBar-CtrlC",
      label: "Control C interrupt",
      foreground: .systemRed,
      monospaced: true
    ) { [weak self] in self?.onSendControlChord?("c") })

    stack.addArrangedSubview(makeTextKey(
      title: "^D",
      width: 34,
      id: "TerminalBar-CtrlD",
      label: "Control D",
      monospaced: true
    ) { [weak self] in self?.onSendControlChord?("d") })

    stack.addArrangedSubview(makeTextKey(
      title: "^Z",
      width: 34,
      id: "TerminalBar-CtrlZ",
      label: "Control Z",
      monospaced: true
    ) { [weak self] in self?.onSendControlChord?("z") })

    stack.addArrangedSubview(makeTextKey(
      title: "⇧Tab",
      width: 44,
      id: "TerminalBar-ShiftTab",
      label: "Shift Tab"
    ) { [weak self] in self?.onSendVirtualKey?(.shiftTab) })

    stack.addArrangedSubview(makeTextKey(
      title: "^L",
      width: 34,
      id: "TerminalBar-CtrlL",
      label: "Control L clear",
      monospaced: true
    ) { [weak self] in self?.onSendControlChord?("l") })

    stack.addArrangedSubview(makeSeparator())

    // High-frequency coding symbols
    let symbols: [(char: String, id: String, label: String)] = [
      ("/", "slash", "Slash"),
      ("-", "minus", "Hyphen"),
      ("_", "underscore", "Underscore"),
      ("~", "tilde", "Tilde"),
      ("|", "pipe", "Pipe"),
      ("\\", "backslash", "Backslash"),
      ("`", "backtick", "Backtick"),
      ("[", "lbracket", "Left bracket"),
      ("]", "rbracket", "Right bracket"),
      ("{", "lbrace", "Left brace"),
      ("}", "rbrace", "Right brace"),
      ("<", "lt", "Less than"),
      (">", "gt", "Greater than"),
      ("\"", "dquote", "Double quote"),
      ("'", "squote", "Single quote"),
      ("$", "dollar", "Dollar"),
      ("#", "hash", "Hash"),
      ("@", "at", "At"),
    ]
    for sym in symbols {
      stack.addArrangedSubview(makeTextKey(
        title: sym.char,
        width: 32,
        id: "TerminalBar-Sym-\(sym.id)",
        label: sym.label,
        monospaced: true,
        fontSize: 16
      ) { [weak self] in self?.onSendText?(sym.char) })
    }

    stack.addArrangedSubview(makeSeparator())

    // Navigation & clipboard
    stack.addArrangedSubview(makeTextKey(
      title: "Home",
      width: 46,
      id: "TerminalBar-Home",
      label: "Home"
    ) { [weak self] in self?.onSendVirtualKey?(.home) })

    stack.addArrangedSubview(makeTextKey(
      title: "End",
      width: 38,
      id: "TerminalBar-End",
      label: "End"
    ) { [weak self] in self?.onSendVirtualKey?(.end) })

    stack.addArrangedSubview(makeTextKey(
      title: "PgUp",
      width: 44,
      id: "TerminalBar-PgUp",
      label: "Page Up"
    ) { [weak self] in self?.onSendVirtualKey?(.pageUp) })

    stack.addArrangedSubview(makeTextKey(
      title: "PgDn",
      width: 44,
      id: "TerminalBar-PgDn",
      label: "Page Down"
    ) { [weak self] in self?.onSendVirtualKey?(.pageDown) })

    stack.addArrangedSubview(makeSymbolKey(
      symbol: "doc.on.clipboard",
      width: 36,
      id: "TerminalBar-Paste",
      label: "Paste"
    ) { [weak self] in self?.onPaste?() })
  }

  // MARK: - Public state updates

  func setModifierStates(ctrl: TerminalModifierState, alt: TerminalModifierState) {
    ctrlState = ctrl
    altState = alt
    ctrlButton.apply(state: ctrl)
    altButton.apply(state: alt)
  }

  func setInputMode(_ mode: TerminalInputMode) {
    guard inputMode != mode else { return }
    inputMode = mode
    updateModeButtonAppearance()
  }

  // MARK: - Appearance

  private func updateModeButtonAppearance() {
    let inPad = inputMode == .controlPad
    let symbolName = inPad ? "keyboard" : "dpad"
    let image = UIImage(systemName: symbolName)?.withConfiguration(
      UIImage.SymbolConfiguration(pointSize: 16, weight: .medium)
    )
    modeButton.setImage(image, for: .normal)
    modeButton.tintColor = inPad ? .white : .label
    modeButton.accessibilityLabel = inPad ? "System keyboard" : "Control pad"
    modeButton.accessibilityValue = inPad ? "Control pad" : "Typing"
    TerminalKeyboardStyle.updateGlassPill(
      modePill,
      interactive: true,
      tint: inPad ? .systemBlue : nil
    )
  }

  // MARK: - Button factories

  private func makeTextKey(
    title: String,
    width: CGFloat,
    id: String,
    label: String,
    foreground: UIColor = .label,
    monospaced: Bool = false,
    fontSize: CGFloat = 13.5,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = InlinePillButton(type: .custom)
    button.translatesAutoresizingMaskIntoConstraints = false
    let font = monospaced
      ? UIFont.monospacedSystemFont(ofSize: fontSize, weight: .medium)
      : UIFont.systemFont(ofSize: fontSize, weight: .medium)
    button.setTitle(title, for: .normal)
    button.setTitleColor(foreground, for: .normal)
    button.titleLabel?.font = font
    button.titleLabel?.lineBreakMode = .byClipping
    button.onTap = { [weak self] in
      self?.hapticLight.impactOccurred(intensity: 0.7)
      onTap()
    }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    NSLayoutConstraint.activate([
      button.widthAnchor.constraint(equalToConstant: width),
      button.heightAnchor.constraint(equalToConstant: 40),
    ])
    return button
  }

  private func makeSymbolKey(
    symbol: String,
    width: CGFloat,
    id: String,
    label: String,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = InlinePillButton(type: .custom)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 14, weight: .medium)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.onTap = { [weak self] in
      self?.hapticLight.impactOccurred(intensity: 0.7)
      onTap()
    }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    NSLayoutConstraint.activate([
      button.widthAnchor.constraint(equalToConstant: width),
      button.heightAnchor.constraint(equalToConstant: 40),
    ])
    return button
  }

  private func makeArrowKey(
    symbol: String,
    key: TerminalVirtualKey,
    id: String,
    label: String
  ) -> UIButton {
    let button = RepeatingKeyButton(type: .custom)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 13.5, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.layer.cornerRadius = 11
    button.layer.cornerCurve = .continuous
    button.onHighlightChanged = { [weak button] highlighted in
      button?.backgroundColor = highlighted ? TerminalKeyboardStyle.inlineKeyHighlightColor : .clear
    }
    button.onFire = { [weak self] in
      self?.onSendVirtualKey?(key)
    }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    NSLayoutConstraint.activate([
      button.widthAnchor.constraint(equalToConstant: 27),
      button.heightAnchor.constraint(equalToConstant: 34),
    ])
    return button
  }

  private func makeSeparator() -> UIView {
    let wrapper = UIView()
    wrapper.translatesAutoresizingMaskIntoConstraints = false
    wrapper.isAccessibilityElement = false

    let line = UIView()
    line.translatesAutoresizingMaskIntoConstraints = false
    line.backgroundColor = .separator
    wrapper.addSubview(line)

    NSLayoutConstraint.activate([
      wrapper.widthAnchor.constraint(equalToConstant: 8),
      wrapper.heightAnchor.constraint(equalToConstant: 34),
      line.centerXAnchor.constraint(equalTo: wrapper.centerXAnchor),
      line.centerYAnchor.constraint(equalTo: wrapper.centerYAnchor),
      line.widthAnchor.constraint(equalToConstant: 0.75),
      line.heightAnchor.constraint(equalToConstant: 18),
    ])
    return wrapper
  }

  // MARK: - Actions

  @objc private func modeToggleTapped() {
    hapticMedium.impactOccurred()
    onToggleInputMode?()
  }

  @objc private func dismissTapped() {
    hapticLight.impactOccurred()
    onDismiss?()
  }

  @objc private func tabLongPressed(_ gesture: UILongPressGestureRecognizer) {
    guard gesture.state == .began else { return }
    hapticMedium.impactOccurred()
    onSendVirtualKey?(.shiftTab)
  }

  @objc private func ctrlTapped() {
    let now = CACurrentMediaTime()
    let next = nextModifierState(current: ctrlState, lastTap: lastCtrlTap, now: now)
    lastCtrlTap = next == .armed ? now : 0
    ctrlState = next
    ctrlButton.apply(state: ctrlState)
    fireModifierHaptic(for: ctrlState)
    onModifierChange?(ctrlState, altState)
  }

  @objc private func altTapped() {
    let now = CACurrentMediaTime()
    let next = nextModifierState(current: altState, lastTap: lastAltTap, now: now)
    lastAltTap = next == .armed ? now : 0
    altState = next
    altButton.apply(state: altState)
    fireModifierHaptic(for: altState)
    onModifierChange?(ctrlState, altState)
  }

  @objc private func ctrlLongPressed(_ gesture: UILongPressGestureRecognizer) {
    guard gesture.state == .began else { return }
    lastCtrlTap = 0
    ctrlState = ctrlState == .locked ? .off : .locked
    ctrlButton.apply(state: ctrlState)
    fireModifierHaptic(for: ctrlState)
    onModifierChange?(ctrlState, altState)
  }

  @objc private func altLongPressed(_ gesture: UILongPressGestureRecognizer) {
    guard gesture.state == .began else { return }
    lastAltTap = 0
    altState = altState == .locked ? .off : .locked
    altButton.apply(state: altState)
    fireModifierHaptic(for: altState)
    onModifierChange?(ctrlState, altState)
  }

  private func nextModifierState(
    current: TerminalModifierState,
    lastTap: CFTimeInterval,
    now: CFTimeInterval
  ) -> TerminalModifierState {
    switch current {
    case .off:
      return .armed
    case .armed:
      return (now - lastTap) <= doubleTapLockWindow ? .locked : .off
    case .locked:
      return .off
    }
  }

  private func fireModifierHaptic(for state: TerminalModifierState) {
    switch state {
    case .off: hapticLight.impactOccurred()
    case .armed: hapticMedium.impactOccurred()
    case .locked: hapticRigid.impactOccurred()
    }
  }
}

// MARK: - InlinePillButton

private final class InlinePillButton: UIButton {
  var onTap: (() -> Void)?
  private let highlightPill = UIView()

  override init(frame: CGRect) {
    super.init(frame: frame)
    highlightPill.translatesAutoresizingMaskIntoConstraints = false
    highlightPill.isUserInteractionEnabled = false
    highlightPill.layer.cornerRadius = 11
    highlightPill.layer.cornerCurve = .continuous
    highlightPill.backgroundColor = .clear
    insertSubview(highlightPill, at: 0)
    NSLayoutConstraint.activate([
      highlightPill.leadingAnchor.constraint(equalTo: leadingAnchor),
      highlightPill.trailingAnchor.constraint(equalTo: trailingAnchor),
      highlightPill.centerYAnchor.constraint(equalTo: centerYAnchor),
      highlightPill.heightAnchor.constraint(equalToConstant: 32),
    ])
    addTarget(self, action: #selector(tapped), for: .touchUpInside)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override var isHighlighted: Bool {
    didSet {
      highlightPill.backgroundColor = isHighlighted
        ? TerminalKeyboardStyle.inlineKeyHighlightColor
        : .clear
    }
  }

  @objc private func tapped() { onTap?() }
}

// MARK: - ModifierKeyButton

private final class ModifierKeyButton: UIButton {
  private let pill = UIView()
  private let lockBar = UIView()
  private let modifierName: String

  init(title: String, width: CGFloat, id: String, name: String) {
    self.modifierName = name
    super.init(frame: .zero)
    translatesAutoresizingMaskIntoConstraints = false

    pill.translatesAutoresizingMaskIntoConstraints = false
    pill.isUserInteractionEnabled = false
    pill.layer.cornerRadius = 11
    pill.layer.cornerCurve = .continuous
    insertSubview(pill, at: 0)

    lockBar.translatesAutoresizingMaskIntoConstraints = false
    lockBar.isUserInteractionEnabled = false
    lockBar.backgroundColor = .white
    lockBar.layer.cornerRadius = 1.25
    lockBar.isHidden = true
    pill.addSubview(lockBar)

    setTitle(title, for: .normal)
    titleLabel?.font = UIFont.systemFont(ofSize: 13.5, weight: .medium)
    setTitleColor(.label, for: .normal)

    NSLayoutConstraint.activate([
      widthAnchor.constraint(equalToConstant: width),
      heightAnchor.constraint(equalToConstant: 40),
      pill.leadingAnchor.constraint(equalTo: leadingAnchor),
      pill.trailingAnchor.constraint(equalTo: trailingAnchor),
      pill.centerYAnchor.constraint(equalTo: centerYAnchor),
      pill.heightAnchor.constraint(equalToConstant: 32),
      lockBar.centerXAnchor.constraint(equalTo: pill.centerXAnchor),
      lockBar.bottomAnchor.constraint(equalTo: pill.bottomAnchor, constant: -2.5),
      lockBar.widthAnchor.constraint(equalToConstant: 14),
      lockBar.heightAnchor.constraint(equalToConstant: 2.5),
    ])

    accessibilityIdentifier = id
    accessibilityLabel = "\(name) modifier"
    accessibilityHint = "Tap once for next key, double tap or hold to lock"
    apply(state: .off)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override var isHighlighted: Bool {
    didSet {
      pill.alpha = isHighlighted ? 0.72 : 1.0
    }
  }

  func apply(state: TerminalModifierState) {
    switch state {
    case .off:
      pill.backgroundColor = .clear
      setTitleColor(.label, for: .normal)
      lockBar.isHidden = true
      accessibilityValue = "Off"
      accessibilityTraits.remove(.selected)
    case .armed:
      pill.backgroundColor = .systemBlue
      setTitleColor(.white, for: .normal)
      lockBar.isHidden = true
      accessibilityValue = "Armed"
      accessibilityTraits.insert(.selected)
    case .locked:
      pill.backgroundColor = .systemBlue
      setTitleColor(.white, for: .normal)
      lockBar.isHidden = false
      accessibilityValue = "Locked"
      accessibilityTraits.insert(.selected)
    }
  }
}
