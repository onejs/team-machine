import UIKit

/// Moshi-inspired floating iOS 26 Liquid Glass mini-dock shown at the bottom of
/// standalone terminal screens when the software keyboard is dismissed.
///
/// Gives one-handed access to Esc, Tab, Ctrl+C, Up/Down, Enter, plus direct
/// triggers for Control Pad Mode (`dpad`) and QWERTY Typing Mode (`keyboard`).
final class TerminalFloatingBarView: UIView {
  static let barHeight: CGFloat = 44
  static let bottomClearance: CGFloat = 58

  var onSendVirtualKey: ((TerminalVirtualKey) -> Void)?
  var onSendControlChord: ((Character) -> Void)?
  var onOpenControlPad: (() -> Void)?
  var onOpenKeyboard: (() -> Void)?

  private let hapticLight = UIImpactFeedbackGenerator(style: .light)
  private let hapticMedium = UIImpactFeedbackGenerator(style: .medium)

  override init(frame: CGRect) {
    super.init(frame: frame)
    translatesAutoresizingMaskIntoConstraints = false
    backgroundColor = .clear
    isOpaque = false
    setupViews()
  }

  @available(*, unavailable)
  required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

  private func setupViews() {
    let container = TerminalKeyboardStyle.makeGlassContainerView(spacing: 8)
    addSubview(container)

    NSLayoutConstraint.activate([
      container.topAnchor.constraint(equalTo: topAnchor),
      container.bottomAnchor.constraint(equalTo: bottomAnchor),
      container.leadingAnchor.constraint(equalTo: leadingAnchor),
      container.trailingAnchor.constraint(equalTo: trailingAnchor),
      container.heightAnchor.constraint(equalToConstant: Self.barHeight),
    ])

    let root = container.contentView

    let actionPill = TerminalKeyboardStyle.makeGlassPillView(interactive: false, tint: nil, cornerRadius: 22)
    root.addSubview(actionPill)

    let stack = UIStackView()
    stack.axis = .horizontal
    stack.spacing = 2
    stack.alignment = .center
    stack.distribution = .fillEqually
    stack.translatesAutoresizingMaskIntoConstraints = false
    actionPill.contentView.addSubview(stack)

    stack.addArrangedSubview(makeTextButton("Esc", id: "TerminalFloat-Esc", label: "Escape") { [weak self] in
      self?.onSendVirtualKey?(.escape)
    })
    stack.addArrangedSubview(makeTextButton("Tab", id: "TerminalFloat-Tab", label: "Tab") { [weak self] in
      self?.onSendVirtualKey?(.tab)
    })
    stack.addArrangedSubview(makeTextButton("^C", id: "TerminalFloat-CtrlC", label: "Control C interrupt", foreground: .systemRed, monospaced: true) { [weak self] in
      self?.onSendControlChord?("c")
    })
    stack.addArrangedSubview(makeRepeatSymbolButton("arrow.up", key: .arrowUp, id: "TerminalFloat-Up", label: "Up arrow"))
    stack.addArrangedSubview(makeRepeatSymbolButton("arrow.down", key: .arrowDown, id: "TerminalFloat-Down", label: "Down arrow"))
    stack.addArrangedSubview(makeSymbolButton("return", id: "TerminalFloat-Enter", label: "Return") { [weak self] in
      self?.onSendVirtualKey?(.enter)
    })

    let padCircle = makeCircleButton(symbol: "dpad", id: "TerminalFloat-ControlPad", label: "Open control pad") { [weak self] in
      self?.hapticMedium.impactOccurred()
      self?.onOpenControlPad?()
    }
    let kbdCircle = makeCircleButton(symbol: "keyboard", id: "TerminalFloat-Keyboard", label: "Open keyboard") { [weak self] in
      self?.hapticMedium.impactOccurred()
      self?.onOpenKeyboard?()
    }
    root.addSubview(padCircle)
    root.addSubview(kbdCircle)

    NSLayoutConstraint.activate([
      actionPill.leadingAnchor.constraint(equalTo: root.leadingAnchor),
      actionPill.topAnchor.constraint(equalTo: root.topAnchor),
      actionPill.bottomAnchor.constraint(equalTo: root.bottomAnchor),

      stack.topAnchor.constraint(equalTo: actionPill.contentView.topAnchor),
      stack.bottomAnchor.constraint(equalTo: actionPill.contentView.bottomAnchor),
      stack.leadingAnchor.constraint(equalTo: actionPill.contentView.leadingAnchor, constant: 6),
      stack.trailingAnchor.constraint(equalTo: actionPill.contentView.trailingAnchor, constant: -6),

      padCircle.leadingAnchor.constraint(equalTo: actionPill.trailingAnchor, constant: 8),
      padCircle.topAnchor.constraint(equalTo: root.topAnchor),
      padCircle.bottomAnchor.constraint(equalTo: root.bottomAnchor),
      padCircle.widthAnchor.constraint(equalToConstant: Self.barHeight),

      kbdCircle.leadingAnchor.constraint(equalTo: padCircle.trailingAnchor, constant: 8),
      kbdCircle.trailingAnchor.constraint(equalTo: root.trailingAnchor),
      kbdCircle.topAnchor.constraint(equalTo: root.topAnchor),
      kbdCircle.bottomAnchor.constraint(equalTo: root.bottomAnchor),
      kbdCircle.widthAnchor.constraint(equalToConstant: Self.barHeight),
    ])
  }

  private func makeTextButton(
    _ title: String,
    id: String,
    label: String,
    foreground: UIColor = .label,
    monospaced: Bool = false,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = UIButton(type: .system)
    button.setTitle(title, for: .normal)
    button.setTitleColor(foreground, for: .normal)
    button.titleLabel?.font = monospaced
      ? UIFont.monospacedSystemFont(ofSize: 13.5, weight: .semibold)
      : UIFont.systemFont(ofSize: 13.5, weight: .medium)
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    button.addAction(UIAction { [weak self] _ in
      self?.hapticLight.impactOccurred(intensity: 0.7)
      onTap()
    }, for: .touchUpInside)
    return button
  }

  private func makeSymbolButton(
    _ symbol: String,
    id: String,
    label: String,
    onTap: @escaping () -> Void
  ) -> UIButton {
    let button = UIButton(type: .system)
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    button.addAction(UIAction { [weak self] _ in
      self?.hapticLight.impactOccurred(intensity: 0.7)
      onTap()
    }, for: .touchUpInside)
    return button
  }

  private func makeRepeatSymbolButton(
    _ symbol: String,
    key: TerminalVirtualKey,
    id: String,
    label: String
  ) -> UIButton {
    let button = RepeatingKeyButton(type: .custom)
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.layer.cornerRadius = 11
    button.layer.cornerCurve = .continuous
    button.onHighlightChanged = { [weak button] highlighted in
      button?.backgroundColor = highlighted ? TerminalKeyboardStyle.inlineKeyHighlightColor : .clear
    }
    button.onFire = { [weak self] in self?.onSendVirtualKey?(key) }
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    return button
  }

  private func makeCircleButton(
    symbol: String,
    id: String,
    label: String,
    onTap: @escaping () -> Void
  ) -> UIVisualEffectView {
    let pill = TerminalKeyboardStyle.makeGlassPillView(interactive: true, tint: nil, cornerRadius: Self.barHeight / 2)
    let button = UIButton(type: .system)
    button.translatesAutoresizingMaskIntoConstraints = false
    button.setImage(
      UIImage(systemName: symbol)?.withConfiguration(
        UIImage.SymbolConfiguration(pointSize: 16, weight: .medium)
      ),
      for: .normal
    )
    button.tintColor = .label
    button.accessibilityIdentifier = id
    button.accessibilityLabel = label
    button.addAction(UIAction { _ in onTap() }, for: .touchUpInside)
    pill.contentView.addSubview(button)
    NSLayoutConstraint.activate([
      button.topAnchor.constraint(equalTo: pill.contentView.topAnchor),
      button.bottomAnchor.constraint(equalTo: pill.contentView.bottomAnchor),
      button.leadingAnchor.constraint(equalTo: pill.contentView.leadingAnchor),
      button.trailingAnchor.constraint(equalTo: pill.contentView.trailingAnchor),
    ])
    return pill
  }
}
