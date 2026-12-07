import UIKit

/// Native iOS 26 Terminal Control Pad ("Keyboard Mode") replacing the system QWERTY
/// keyboard via `UIResponder.inputView` without losing focus or breaking avoidance.
///
/// Two-column layout aligned to the exact 10pt outer edges of `TerminalAccessoryView`:
/// - Left column: tactile D-pad + continuous velocity-scaled swipe trackpad with
///   corner navigation slots (PgUp, PgDn, Home, End) and center Enter
/// - Right column: native `UISegmentedControl` (Actions | Symbols) over crisp
///   tactile key grid + persistent bottom row (hold-repeat Backspace, Space, Return)
final class TerminalControlPadView: UIInputView {
  var onSendText: ((String) -> Void)?
  var onSendVirtualKey: ((TerminalVirtualKey) -> Void)?
  var onSendControlChord: ((Character) -> Void)?
  var onPaste: (() -> Void)?

  private let hapticLight = UIImpactFeedbackGenerator(style: .light)
  private let hapticMedium = UIImpactFeedbackGenerator(style: .medium)
  private let selectionHaptic = UISelectionFeedbackGenerator()

  private let segmented = UISegmentedControl(items: ["Actions", "Symbols"])
  private let actionsGrid = UIStackView()
  private let symbolsGrid = UIStackView()
  private var shadowButtons: [UIButton] = []
  private var trackpad: TerminalTrackpadView!

  init() {
    super.init(frame: CGRect(x: 0, y: 0, width: 390, height: 262), inputViewStyle: .keyboard)
    allowsSelfSizing = true
    autoresizingMask = [.flexibleWidth]
    setupViews()
    registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
      self.refreshKeyShadows()
    }
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override var intrinsicContentSize: CGSize {
    CGSize(width: UIView.noIntrinsicMetric, height: 262)
  }

  private func setupViews() {
    let columns = UIStackView()
    columns.axis = .horizontal
    columns.spacing = 10
    columns.alignment = .fill
    columns.translatesAutoresizingMaskIntoConstraints = false
    addSubview(columns)

    NSLayoutConstraint.activate([
      columns.topAnchor.constraint(equalTo: topAnchor, constant: 10),
      columns.leadingAnchor.constraint(equalTo: safeAreaLayoutGuide.leadingAnchor, constant: 12),
      columns.trailingAnchor.constraint(equalTo: safeAreaLayoutGuide.trailingAnchor, constant: -12),
      columns.bottomAnchor.constraint(equalTo: safeAreaLayoutGuide.bottomAnchor, constant: -10),
    ])

    // Left column: Tactile D-Pad + Swipe Trackpad
    let pad = TerminalTrackpadView()
    pad.translatesAutoresizingMaskIntoConstraints = false
    pad.onSendVirtualKey = { [weak self] key in self?.onSendVirtualKey?(key) }
    self.trackpad = pad
    columns.addArrangedSubview(pad)

    // Right column: Segmented deck (Actions | Symbols) + persistent Backspace / Space / Return
    let rightColumn = UIStackView()
    rightColumn.axis = .vertical
    rightColumn.spacing = 8
    rightColumn.alignment = .fill
    rightColumn.translatesAutoresizingMaskIntoConstraints = false
    columns.addArrangedSubview(rightColumn)

    NSLayoutConstraint.activate([
      pad.widthAnchor.constraint(equalTo: columns.widthAnchor, multiplier: 0.45),
    ])

    segmented.selectedSegmentIndex = 0
    segmented.translatesAutoresizingMaskIntoConstraints = false
    segmented.accessibilityIdentifier = "TerminalPad-Segment"
    segmented.addTarget(self, action: #selector(segmentChanged), for: .valueChanged)
    segmented.heightAnchor.constraint(equalToConstant: 32).isActive = true
    rightColumn.addArrangedSubview(segmented)

    let deckHost = UIView()
    deckHost.translatesAutoresizingMaskIntoConstraints = false
    rightColumn.addArrangedSubview(deckHost)

    configureGrid(actionsGrid, rows: [
      [
        makeDeckKey(title: "^C", id: "TerminalPad-CtrlC", label: "Control C interrupt", foreground: .systemRed, monospaced: true) { [weak self] in
          self?.onSendControlChord?("c")
        },
        makeDeckKey(title: "^D", id: "TerminalPad-CtrlD", label: "Control D", monospaced: true) { [weak self] in
          self?.onSendControlChord?("d")
        },
        makeDeckKey(title: "^Z", id: "TerminalPad-CtrlZ", label: "Control Z", monospaced: true) { [weak self] in
          self?.onSendControlChord?("z")
        },
      ],
      [
        makeDeckKey(title: "^R", id: "TerminalPad-CtrlR", label: "Control R search", monospaced: true) { [weak self] in
          self?.onSendControlChord?("r")
        },
        makeDeckKey(title: "^L", id: "TerminalPad-CtrlL", label: "Control L clear", monospaced: true) { [weak self] in
          self?.onSendControlChord?("l")
        },
        makeDeckKey(title: "⇧Tab", id: "TerminalPad-ShiftTab", label: "Shift Tab") { [weak self] in
          self?.onSendVirtualKey?(.shiftTab)
        },
      ],
      [
        makeDeckKey(title: "^A", id: "TerminalPad-CtrlA", label: "Control A line start", monospaced: true) { [weak self] in
          self?.onSendControlChord?("a")
        },
        makeDeckKey(title: "^E", id: "TerminalPad-CtrlE", label: "Control E line end", monospaced: true) { [weak self] in
          self?.onSendControlChord?("e")
        },
        makeDeckSymbolKey(symbol: "doc.on.clipboard", id: "TerminalPad-Paste", label: "Paste") { [weak self] in
          self?.onPaste?()
        },
      ],
    ])

    configureGrid(symbolsGrid, rows: [
      [
        makeSymbolDeckKey("/", id: "slash", label: "Slash"),
        makeSymbolDeckKey("-", id: "minus", label: "Hyphen"),
        makeSymbolDeckKey("_", id: "underscore", label: "Underscore"),
        makeSymbolDeckKey("~", id: "tilde", label: "Tilde"),
      ],
      [
        makeSymbolDeckKey("|", id: "pipe", label: "Pipe"),
        makeSymbolDeckKey("\\", id: "backslash", label: "Backslash"),
        makeSymbolDeckKey("`", id: "backtick", label: "Backtick"),
        makeSymbolDeckKey("$", id: "dollar", label: "Dollar"),
      ],
      [
        makeSymbolDeckKey("[", id: "lbracket", label: "Left bracket"),
        makeSymbolDeckKey("]", id: "rbracket", label: "Right bracket"),
        makeSymbolDeckKey("{", id: "lbrace", label: "Left brace"),
        makeSymbolDeckKey("}", id: "rbrace", label: "Right brace"),
      ],
    ])

    symbolsGrid.isHidden = true
    symbolsGrid.alpha = 0

    deckHost.addSubview(actionsGrid)
    deckHost.addSubview(symbolsGrid)
    for grid in [actionsGrid, symbolsGrid] {
      NSLayoutConstraint.activate([
        grid.topAnchor.constraint(equalTo: deckHost.topAnchor),
        grid.bottomAnchor.constraint(equalTo: deckHost.bottomAnchor),
        grid.leadingAnchor.constraint(equalTo: deckHost.leadingAnchor),
        grid.trailingAnchor.constraint(equalTo: deckHost.trailingAnchor),
      ])
    }

    // Bottom utility row (flush with bottom of trackpad): Backspace, Space, Return
    let bottomRow = UIStackView()
    bottomRow.axis = .horizontal
    bottomRow.spacing = 6
    bottomRow.alignment = .fill
    bottomRow.translatesAutoresizingMaskIntoConstraints = false
    bottomRow.heightAnchor.constraint(equalToConstant: 42).isActive = true
    rightColumn.addArrangedSubview(bottomRow)

    let backspace = makeRepeatingDeckKey(
      symbol: "delete.left",
      id: "TerminalPad-Backspace",
      label: "Backspace",
      background: TerminalKeyboardStyle.secondaryKeyCapColor
    ) { [weak self] in self?.onSendVirtualKey?(.backspace) }
    backspace.widthAnchor.constraint(equalToConstant: 48).isActive = true

    let space = makeDeckSymbolKey(
      symbol: "space",
      id: "TerminalPad-Space",
      label: "Space"
    ) { [weak self] in self?.onSendVirtualKey?(.space) }

    let enter = makeDeckSymbolKey(
      symbol: "return",
      id: "TerminalPad-Return",
      label: "Return",
      foreground: .white,
      background: .systemBlue
    ) { [weak self] in self?.onSendVirtualKey?(.enter) }
    enter.widthAnchor.constraint(equalToConstant: 64).isActive = true

    bottomRow.addArrangedSubview(backspace)
    bottomRow.addArrangedSubview(space)
    bottomRow.addArrangedSubview(enter)

    accessibilityIdentifier = "TerminalControlPad"
    refreshKeyShadows()
  }

  private func configureGrid(_ grid: UIStackView, rows: [[UIButton]]) {
    grid.axis = .vertical
    grid.spacing = 6
    grid.distribution = .fillEqually
    grid.translatesAutoresizingMaskIntoConstraints = false

    for rowButtons in rows {
      let row = UIStackView(arrangedSubviews: rowButtons)
      row.axis = .horizontal
      row.spacing = 6
      row.distribution = .fillEqually
      grid.addArrangedSubview(row)
    }
  }

  private func makeSymbolDeckKey(_ char: String, id: String, label: String) -> UIButton {
    makeDeckKey(
      title: char,
      id: "TerminalPad-Sym-\(id)",
      label: label,
      monospaced: true,
      fontSize: 17
    ) { [weak self] in self?.onSendText?(char) }
  }

  private func makeDeckKey(
    title: String,
    id: String,
    label: String,
    foreground: UIColor = .label,
    background: UIColor = TerminalKeyboardStyle.keyCapColor,
    monospaced: Bool = false,
    fontSize: CGFloat = 14.5,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = PadKeyButton(baseColor: background)
    button.setTitle(title, for: .normal)
    button.setTitleColor(foreground, for: .normal)
    button.titleLabel?.font = monospaced
      ? UIFont.monospacedSystemFont(ofSize: fontSize, weight: .semibold)
      : UIFont.systemFont(ofSize: fontSize, weight: .medium)
    button.onTap = { [weak self] in
      self?.hapticLight.impactOccurred(intensity: 0.75)
      onTap()
    }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    shadowButtons.append(button)
    return button
  }

  private func makeDeckSymbolKey(
    symbol: String,
    id: String,
    label: String,
    foreground: UIColor = .label,
    background: UIColor = TerminalKeyboardStyle.keyCapColor,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = PadKeyButton(baseColor: background)
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 15.5, weight: .medium)
      ),
      for: .normal
    )
    button.tintColor = foreground
    button.onTap = { [weak self] in
      if foreground == .white {
        self?.hapticMedium.impactOccurred()
      } else {
        self?.hapticLight.impactOccurred(intensity: 0.75)
      }
      onTap()
    }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    shadowButtons.append(button)
    return button
  }

  private func makeRepeatingDeckKey(
    symbol: String,
    id: String,
    label: String,
    background: UIColor,
    onFire: @escaping () -> Void
  ) -> RepeatingKeyButton {
    let button = RepeatingKeyButton(type: .custom)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.backgroundColor = background
    button.layer.cornerRadius = 11
    button.layer.cornerCurve = .continuous
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 15.5, weight: .medium)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.onHighlightChanged = { [weak button] highlighted in
      UIView.animate(withDuration: 0.08) {
        button?.backgroundColor = highlighted ? TerminalKeyboardStyle.keyCapHighlightColor : background
        button?.transform = highlighted ? CGAffineTransform(scaleX: 0.96, y: 0.96) : .identity
      }
    }
    button.onFire = onFire
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    shadowButtons.append(button)
    return button
  }

  private func refreshKeyShadows() {
    for button in shadowButtons {
      TerminalKeyboardStyle.applyKeyShadow(to: button.layer, traits: traitCollection)
    }
    trackpad?.refreshAppearance()
  }

  @objc private func segmentChanged() {
    selectionHaptic.selectionChanged()
    let showSymbols = segmented.selectedSegmentIndex == 1
    actionsGrid.isHidden = false
    symbolsGrid.isHidden = false
    UIView.animate(withDuration: 0.14, animations: {
      self.actionsGrid.alpha = showSymbols ? 0 : 1
      self.symbolsGrid.alpha = showSymbols ? 1 : 0
    }, completion: { _ in
      self.actionsGrid.isHidden = showSymbols
      self.symbolsGrid.isHidden = !showSymbols
    })
  }
}

// MARK: - PadKeyButton

private final class PadKeyButton: UIButton {
  var onTap: (() -> Void)?
  private let baseColor: UIColor

  init(baseColor: UIColor) {
    self.baseColor = baseColor
    super.init(frame: .zero)
    translatesAutoresizingMaskIntoConstraints = false
    backgroundColor = baseColor
    layer.cornerRadius = 11
    layer.cornerCurve = .continuous
    addTarget(self, action: #selector(tapped), for: .touchUpInside)
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  override var isHighlighted: Bool {
    didSet {
      guard oldValue != isHighlighted else { return }
      UIView.animate(withDuration: 0.08) {
        self.backgroundColor = self.isHighlighted
          ? (self.baseColor == .systemBlue
            ? UIColor.systemBlue.withAlphaComponent(0.78)
            : TerminalKeyboardStyle.keyCapHighlightColor)
          : self.baseColor
        self.transform = self.isHighlighted ? CGAffineTransform(scaleX: 0.96, y: 0.96) : .identity
      }
    }
  }

  @objc private func tapped() { onTap?() }
}

// MARK: - TerminalTrackpadView (D-Pad + Velocity Swipe Trackpad)

private final class TerminalTrackpadView: UIView, UIGestureRecognizerDelegate {
  var onSendVirtualKey: ((TerminalVirtualKey) -> Void)?

  private let selectionHaptic = UISelectionFeedbackGenerator()
  private let impactHaptic = UIImpactFeedbackGenerator(style: .light)

  private let puckView = UIView()
  private var accumulatedX: CGFloat = 0
  private var accumulatedY: CGFloat = 0
  private var lastPanPoint: CGPoint = .zero

  private let upButton = RepeatingKeyButton(type: .custom)
  private let downButton = RepeatingKeyButton(type: .custom)
  private let leftButton = RepeatingKeyButton(type: .custom)
  private let rightButton = RepeatingKeyButton(type: .custom)
  private let centerButton = UIButton(type: .custom)

  override init(frame: CGRect) {
    super.init(frame: frame)
    backgroundColor = TerminalKeyboardStyle.trackpadSurfaceColor
    layer.cornerRadius = 22
    layer.cornerCurve = .continuous
    layer.borderWidth = 0.5
    accessibilityIdentifier = "TerminalPad-Trackpad"

    setupControls()
    setupGestures()
    refreshAppearance()
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  func refreshAppearance() {
    layer.borderColor = TerminalKeyboardStyle.trackpadBorderColor.cgColor
    TerminalKeyboardStyle.applyKeyShadow(to: layer, traits: traitCollection)
  }

  private func setupControls() {
    configureDirectionButton(upButton, symbol: "chevron.up", key: .arrowUp, id: "TerminalPad-Up", label: "Up arrow")
    configureDirectionButton(downButton, symbol: "chevron.down", key: .arrowDown, id: "TerminalPad-Down", label: "Down arrow")
    configureDirectionButton(leftButton, symbol: "chevron.left", key: .arrowLeft, id: "TerminalPad-Left", label: "Left arrow")
    configureDirectionButton(rightButton, symbol: "chevron.right", key: .arrowRight, id: "TerminalPad-Right", label: "Right arrow")

    centerButton.translatesAutoresizingMaskIntoConstraints = false
    centerButton.backgroundColor = TerminalKeyboardStyle.trackpadCenterColor
    centerButton.layer.cornerRadius = 21
    centerButton.layer.cornerCurve = .continuous
    centerButton.setImage(
      UIImage(systemName: "return")?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
      ),
      for: .normal
    )
    centerButton.tintColor = .secondaryLabel
    centerButton.addTarget(self, action: #selector(centerTapped), for: .touchUpInside)
    centerButton.accessibilityIdentifier = "TerminalPad-Enter"
    centerButton.accessibilityLabel = "Enter"
    addSubview(centerButton)

    let pgUp = makeCornerButton(symbol: "chevron.up.2", key: .pageUp, id: "TerminalPad-PgUp", label: "Page Up")
    let pgDn = makeCornerButton(symbol: "chevron.down.2", key: .pageDown, id: "TerminalPad-PgDn", label: "Page Down")
    let home = makeCornerButton(symbol: "arrow.left.to.line", key: .home, id: "TerminalPad-Home", label: "Home")
    let end = makeCornerButton(symbol: "arrow.right.to.line", key: .end, id: "TerminalPad-End", label: "End")

    // Subtle floating puck that follows thumb during continuous trackpad scrub
    puckView.frame = CGRect(x: 0, y: 0, width: 34, height: 34)
    puckView.layer.cornerRadius = 17
    puckView.backgroundColor = UIColor.systemBlue.withAlphaComponent(0.22)
    puckView.layer.borderWidth = 1.5
    puckView.layer.borderColor = UIColor.systemBlue.withAlphaComponent(0.55).cgColor
    puckView.alpha = 0
    puckView.isUserInteractionEnabled = false
    addSubview(puckView)

    NSLayoutConstraint.activate([
      centerButton.centerXAnchor.constraint(equalTo: centerXAnchor),
      centerButton.centerYAnchor.constraint(equalTo: centerYAnchor),
      centerButton.widthAnchor.constraint(equalToConstant: 42),
      centerButton.heightAnchor.constraint(equalToConstant: 42),

      upButton.centerXAnchor.constraint(equalTo: centerXAnchor),
      upButton.topAnchor.constraint(equalTo: topAnchor, constant: 10),
      upButton.bottomAnchor.constraint(equalTo: centerButton.topAnchor, constant: -4),
      upButton.widthAnchor.constraint(equalToConstant: 56),

      downButton.centerXAnchor.constraint(equalTo: centerXAnchor),
      downButton.topAnchor.constraint(equalTo: centerButton.bottomAnchor, constant: 4),
      downButton.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -10),
      downButton.widthAnchor.constraint(equalToConstant: 56),

      leftButton.centerYAnchor.constraint(equalTo: centerYAnchor),
      leftButton.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
      leftButton.trailingAnchor.constraint(equalTo: centerButton.leadingAnchor, constant: -4),
      leftButton.heightAnchor.constraint(equalToConstant: 56),

      rightButton.centerYAnchor.constraint(equalTo: centerYAnchor),
      rightButton.leadingAnchor.constraint(equalTo: centerButton.trailingAnchor, constant: 4),
      rightButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
      rightButton.heightAnchor.constraint(equalToConstant: 56),

      pgUp.topAnchor.constraint(equalTo: topAnchor, constant: 6),
      pgUp.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
      pgDn.topAnchor.constraint(equalTo: topAnchor, constant: 6),
      pgDn.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
      home.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
      home.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
      end.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
      end.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
    ])
  }

  private func configureDirectionButton(
    _ button: RepeatingKeyButton,
    symbol: String,
    key: TerminalVirtualKey,
    id: String,
    label: String
  ) {
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 16, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.layer.cornerRadius = 14
    button.layer.cornerCurve = .continuous
    button.onHighlightChanged = { [weak button] highlighted in
      UIView.animate(withDuration: 0.08) {
        button?.backgroundColor = highlighted ? TerminalKeyboardStyle.inlineKeyHighlightColor : .clear
        button?.transform = highlighted ? CGAffineTransform(scaleX: 0.92, y: 0.92) : .identity
      }
    }
    button.onFire = { [weak self] in self?.onSendVirtualKey?(key) }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    addSubview(button)
  }

  private func makeCornerButton(
    symbol: String,
    key: TerminalVirtualKey,
    id: String,
    label: String
  ) -> UIButton {
    let button = UIButton(type: .system)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 12, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .secondaryLabel
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    button.addAction(UIAction { [weak self] _ in
      self?.impactHaptic.impactOccurred(intensity: 0.65)
      self?.onSendVirtualKey?(key)
    }, for: .touchUpInside)
    addSubview(button)
    NSLayoutConstraint.activate([
      button.widthAnchor.constraint(equalToConstant: 34),
      button.heightAnchor.constraint(equalToConstant: 34),
    ])
    return button
  }

  private func setupGestures() {
    let pan = UIPanGestureRecognizer(target: self, action: #selector(handleTrackpadPan(_:)))
    pan.cancelsTouchesInView = true
    pan.delegate = self
    addGestureRecognizer(pan)
  }

  @objc private func centerTapped() {
    impactHaptic.impactOccurred()
    UIView.animate(withDuration: 0.08, animations: {
      self.centerButton.transform = CGAffineTransform(scaleX: 0.90, y: 0.90)
    }, completion: { _ in
      UIView.animate(withDuration: 0.12) { self.centerButton.transform = .identity }
    })
    onSendVirtualKey?(.enter)
  }

  @objc private func handleTrackpadPan(_ gesture: UIPanGestureRecognizer) {
    let point = gesture.location(in: self)
    switch gesture.state {
    case .began:
      // Stop any directional hold-repeat when drag scrub begins
      for btn in [upButton, downButton, leftButton, rightButton] {
        btn.stopRepeating()
      }
      accumulatedX = 0
      accumulatedY = 0
      lastPanPoint = point
      selectionHaptic.prepare()
      puckView.center = clampedPuckCenter(point)
      UIView.animate(withDuration: 0.12) { self.puckView.alpha = 1 }

    case .changed:
      let dx = point.x - lastPanPoint.x
      let dy = point.y - lastPanPoint.y
      lastPanPoint = point
      puckView.center = clampedPuckCenter(point)

      let velocity = gesture.velocity(in: self)
      let speed = hypot(velocity.x, velocity.y)
      // Two-gear adaptive step: 18pt precision slow drag, 10pt fast scrub
      let step: CGFloat = speed > 320 ? 10 : 18

      accumulatedX += dx
      accumulatedY += dy

      while accumulatedX >= step {
        accumulatedX -= step
        selectionHaptic.selectionChanged()
        onSendVirtualKey?(.arrowRight)
      }
      while accumulatedX <= -step {
        accumulatedX += step
        selectionHaptic.selectionChanged()
        onSendVirtualKey?(.arrowLeft)
      }
      while accumulatedY >= step {
        accumulatedY -= step
        selectionHaptic.selectionChanged()
        onSendVirtualKey?(.arrowDown)
      }
      while accumulatedY <= -step {
        accumulatedY += step
        selectionHaptic.selectionChanged()
        onSendVirtualKey?(.arrowUp)
      }

    case .ended, .cancelled, .failed:
      accumulatedX = 0
      accumulatedY = 0
      UIView.animate(withDuration: 0.16) { self.puckView.alpha = 0 }

    default:
      break
    }
  }

  private func clampedPuckCenter(_ point: CGPoint) -> CGPoint {
    let inset: CGFloat = 20
    return CGPoint(
      x: min(max(point.x, inset), max(inset, bounds.width - inset)),
      y: min(max(point.y, inset), max(inset, bounds.height - inset))
    )
  }

  func gestureRecognizer(
    _ gestureRecognizer: UIGestureRecognizer,
    shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer
  ) -> Bool {
    false
  }
}
