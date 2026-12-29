#if canImport(UIKit)
    import SwiftUI
    import UIKit

    // The simple inputs under `theme.design: platform` (#4074): UIKit's switch, segmented control and
    // pop-up button, and the checkmarks iOS uses where it has no control (a checkbox and a radio
    // group). What a tap does, the identifiers, labels, values and traits are those of the Material
    // drawing. A refused change puts the control back to the stored value.

    /// How far a label beside a disabled system control fades, as the control itself does.
    private let disabledLabelOpacity = 0.5

    // MARK: Switch

    /// A `UISwitch` and its label. The row is the one accessibility element, as with the Material
    /// drawing, and a tap on the label toggles too, because automation taps an element's centre.
    @MainActor
    struct PrototypePlatformSwitchView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        let node: PrototypeNode
        let model: PrototypeModel

        private var isOn: Bool { model.state[node.stateKey ?? ""]?.boolValue ?? false }

        private func toggle() {
            guard isEnabled, let key = node.stateKey else { return }
            model.toggle(key, then: node.onTap ?? [])
        }

        var body: some View {
            HStack(spacing: 8) {
                if let label = node.label {
                    // The gesture stays off the switch, which would otherwise toggle twice.
                    Text(label)
                        .opacity(isEnabled ? 1 : disabledLabelOpacity)
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                        .onTapGesture(perform: toggle)
                }
                PrototypeSystemSwitch(
                    isOn: isOn,
                    tint: palette.themed ? UIColor(ComponentColors(palette: palette).switchOn) : nil,
                    toggle: { toggle(); return isOn }
                )
            }
            .frame(minHeight: 44)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(node.label ?? "")
            .accessibilityValue(isOn ? "1" : "0")
            .accessibilityAddTraits([.isButton, .isToggle])
            .accessibilityAction(.default, toggle)
        }
    }

    /// Out of the accessibility tree by UIKit's own flags: an XCUITest snapshot lists a hosted
    /// `UISwitch` whatever SwiftUI's `accessibilityHidden` says (#10899), and honours these.
    private final class PrototypeUnlistedSwitch: UISwitch {
        override var isAccessibilityElement: Bool { get { false } set {} }
        override var accessibilityElementsHidden: Bool { get { true } set {} }
    }

    private struct PrototypeSystemSwitch: UIViewRepresentable {
        let isOn: Bool
        let tint: UIColor?
        /// Asks for the change and answers what the key holds afterwards.
        let toggle: @MainActor () -> Bool

        @MainActor
        final class Coordinator: NSObject {
            var toggle: @MainActor () -> Bool
            init(toggle: @escaping @MainActor () -> Bool) { self.toggle = toggle }

            @objc func changed(_ sender: UISwitch) {
                let stored = toggle()
                if sender.isOn != stored { sender.setOn(stored, animated: true) }
            }
        }

        func makeCoordinator() -> Coordinator { Coordinator(toggle: toggle) }

        func makeUIView(context: Context) -> UISwitch {
            let view = PrototypeUnlistedSwitch()
            view.isOn = isOn
            view.addTarget(context.coordinator, action: #selector(Coordinator.changed), for: .valueChanged)
            return view
        }

        func updateUIView(_ view: UISwitch, context: Context) {
            context.coordinator.toggle = toggle
            view.isEnabled = context.environment.isEnabled
            view.onTintColor = tint
            if view.isOn != isOn { view.setOn(isOn, animated: view.window != nil) }
        }

        /// The size a switch gives itself: since iOS 26 it draws wider than its intrinsic size and
        /// cuts its trailing edge off in a frame of that size.
        private static let drawnSize = UISwitch().frame.size

        func sizeThatFits(_: ProposedViewSize, uiView: UISwitch, context _: Context) -> CGSize? {
            let own = uiView.intrinsicContentSize
            return CGSize(width: max(own.width, Self.drawnSize.width), height: max(own.height, Self.drawnSize.height))
        }
    }

    /// The system's switch at the end of a list row. It shows the row's state and leaves every touch to
    /// the row, which is one button: a switch that took its own would toggle beside it.
    @MainActor
    struct PrototypePlatformSwitchMark: View {
        @Environment(\.prototypePalette) private var palette
        let isOn: Bool

        var body: some View {
            PrototypeSystemSwitch(
                isOn: isOn,
                tint: palette.themed ? UIColor(ComponentColors(palette: palette).switchOn) : nil,
                toggle: { isOn }
            )
            .allowsHitTesting(false)
        }
    }

    // MARK: Chip, floating action button

    /// iOS has no chip: a gray capsule, as over a list of search results, filled while it is selected.
    @MainActor
    struct PrototypePlatformChipView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let checked = node.stateKey.flatMap { model.state[$0]?.boolValue }
            let isOn = checked ?? false
            let chip = Button { model.activate(.node(node)) } label: {
                Text(node.label ?? "")
                    .font(.subheadline)
                    .foregroundColor(colors.authored(style?.color) ?? (isOn ? colors.onPrimary : colors.content))
                    .opacity(isEnabled ? 1 : 0.4)
                    .padding(.horizontal, 14)
                    .frame(height: 34)
                    .background(Capsule().fill(isOn ? colors.primary : Color(UIColor.tertiarySystemFill)))
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if checked != nil {
                chip.accessibilityValue(isOn ? "checked" : "unchecked").accessibilityAddTraits(isOn ? .isSelected : [])
            } else {
                chip
            }
        }
    }

    /// iOS has no floating action button: its prominent button, round or a capsule, on glass since iOS 26.
    @MainActor
    struct PrototypePlatformFabView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?
        let label: String
        var icon: String?
        var tap: (() -> Void)?

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let (side, glyph): (CGFloat, CGFloat) = switch node.label == nil ? node.size : nil {
            case "small": (30, 17)
            case "large": (56, 32)
            default: (38, 21)
            }
            let button = Button { if let tap { tap() } else { model.activate(.node(node)) } } label: {
                HStack(spacing: 8) {
                    if let symbol = prototypeSymbol(icon ?? node.icon) {
                        PrototypeGlyph(symbol: symbol).font(.system(size: glyph, weight: .medium))
                    }
                    if node.label != nil { Text(label).font(.body.weight(.semibold)) }
                }
                .foregroundColor(
                    isEnabled ? colors.authored(style?.color) ?? colors.onPrimary : Color(UIColor.tertiaryLabel)
                )
                .padding(.horizontal, node.label == nil ? 0 : 6)
                .frame(minWidth: side, minHeight: side)
            }
            .buttonBorderShape(node.label == nil ? .circle : .capsule)
            .tint(colors.primary)
            if #available(iOS 26, *) {
                button.buttonStyle(.glassProminent)
            } else {
                button.buttonStyle(.borderedProminent).shadow(color: .black.opacity(0.2), radius: 6, y: 3)
            }
        }
    }

    // MARK: Icon button

    /// SwiftUI's round button in the style nearest to the variant; iOS has no outlined one, so that is
    /// the gray one.
    @MainActor
    struct PrototypePlatformIconButtonView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let color = colors.authored(style?.color)
            Group {
                switch node.variant {
                case "filled": button(color ?? colors.onPrimary).buttonStyle(.borderedProminent)
                case "tonal": button(color ?? colors.primary).buttonStyle(.bordered)
                case "outlined": button(color ?? colors.content).buttonStyle(.bordered).tint(.gray)
                default: button(color ?? colors.primary).buttonStyle(.borderless)
                }
            }
            .buttonBorderShape(.circle)
            .tint(colors.primary)
            .frame(minWidth: 44, minHeight: 44)
        }

        private func button(_ color: Color) -> some View {
            Button { model.activate(.node(node)) } label: {
                ZStack {
                    if let symbol = prototypeSymbol(node.icon) { PrototypeGlyph(symbol: symbol) }
                }
                .font(.title3)
                .foregroundColor(isEnabled ? color : Color(UIColor.tertiaryLabel))
                .frame(minWidth: 24, minHeight: 24)
            }
        }
    }

    // MARK: Checkbox, radio group

    /// The circle that fills with a checkmark, alone or at the end of a list row.
    @MainActor
    struct PrototypePlatformCheckMark: View {
        @Environment(\.prototypePalette) private var palette
        let isOn: Bool

        var body: some View {
            let colors = ComponentColors(palette: palette)
            PrototypeGlyph(symbol: isOn ? "checkmark.circle.fill" : "circle")
                .font(.title2)
                .foregroundColor(isOn ? colors.primary : colors.contentVariant)
        }
    }

    /// iOS has no checkbox: the circle that fills with a checkmark, as when choosing several rows of
    /// a system list.
    @MainActor
    struct PrototypePlatformCheckboxView: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let isOn = model.state[node.stateKey ?? ""]?.boolValue ?? false
            Button {
                guard let key = node.stateKey else { return }
                model.toggle(key, then: node.onTap ?? [])
            } label: {
                HStack(spacing: 12) {
                    PrototypePlatformCheckMark(isOn: isOn)
                    if let label = node.label { Text(label) }
                }
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(isOn ? "checked" : "unchecked")
            .accessibilityAddTraits(isOn ? .isSelected : [])
        }
    }

    /// iOS has no radio button: rows with a checkmark after the chosen one, as in a Settings list.
    @MainActor
    struct PrototypePlatformRadioGroupView: View {
        @Environment(\.prototypePalette) private var palette
        private var colors: ComponentColors { ComponentColors(palette: palette) }
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?

        var body: some View {
            let selected = node.selectedOption(state: model.state)
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array((node.options ?? []).enumerated()), id: \.offset) { index, option in
                    let isSelected = index == selected
                    Button { model.activate(.option(node, option)) } label: {
                        HStack(spacing: 12) {
                            Text(option.label).foregroundColor(colors.authored(style?.color) ?? colors.content)
                                .frame(maxWidth: .infinity, alignment: .leading)
                            PrototypeGlyph(symbol: "checkmark")
                                .font(.body.weight(.semibold))
                                .foregroundColor(colors.primary)
                                .opacity(isSelected ? 1 : 0)
                        }
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(option.label)
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                    .prototypeIdentifier(node.partIdentifier(option.value))
                }
            }
        }
    }

    // MARK: Segmented button

    @MainActor
    struct PrototypePlatformSegmentedView: View {
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let colors = ComponentColors(palette: palette)
            PrototypeSystemSegments(
                node: node,
                selected: node.selectedOption(state: model.state),
                tint: palette.themed ? UIColor(colors.tonal) : nil,
                text: palette.themed ? UIColor(colors.content) : nil,
                choose: { index in
                    if let option = node.options?[index] { model.activate(.option(node, option)) }
                    return node.selectedOption(state: model.state)
                }
            )
            .frame(maxWidth: .infinity, minHeight: 44)
        }
    }

    /// Says each option as a button of its own, with the identifier `<tag>.<value>`: a system
    /// segment has no place for one.
    private final class PrototypeListedSegments: UISegmentedControl {
        final class Segment: UIAccessibilityElement {
            var activate: (() -> Void)?
            override func accessibilityActivate() -> Bool {
                activate?()
                return activate != nil
            }
        }

        private(set) var segments: [Segment] = []
        var geometry: PrototypeSegments {
            PrototypeSegments(
                count: numberOfSegments,
                size: bounds.size,
                rightToLeft: effectiveUserInterfaceLayoutDirection == .rightToLeft
            )
        }

        override var isAccessibilityElement: Bool { get { false } set {} }
        override var accessibilityElements: [Any]? { get { segments } set {} }

        func list(_ node: PrototypeNode, choose: @escaping (Int) -> Void) {
            let options = node.options ?? []
            if segments.count != options.count {
                segments = options.map { _ in Segment(accessibilityContainer: self) }
            }
            for (index, option) in options.enumerated() {
                let segment = segments[index]
                segment.accessibilityIdentifier = node.partIdentifier(option.value)
                segment.accessibilityLabel = option.label
                segment.activate = { [weak self] in
                    if self?.isEnabled == true { choose(index) }
                }
            }
            describe()
        }

        /// The parts of the listing that follow the selection, the enabled state and the layout.
        func describe() {
            for (index, segment) in segments.enumerated() {
                var traits: UIAccessibilityTraits = .button
                if index == selectedSegmentIndex { traits.insert(.selected) }
                if !isEnabled { traits.insert(.notEnabled) }
                segment.accessibilityTraits = traits
                segment.accessibilityFrameInContainerSpace = geometry.frame(index)
            }
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            describe()
        }
    }

    private struct PrototypeSystemSegments: UIViewRepresentable {
        let node: PrototypeNode
        let selected: Int?
        let tint: UIColor?
        let text: UIColor?
        /// Runs the option and answers which one the key holds afterwards.
        let choose: @MainActor (Int) -> Int?

        @MainActor
        final class Coordinator: NSObject, UIGestureRecognizerDelegate {
            var choose: @MainActor (Int) -> Int?
            var titles: [String] = []
            private var selectedAtTouchDown: Int?

            init(choose: @escaping @MainActor (Int) -> Int?) { self.choose = choose }

            func run(_ index: Int, on control: PrototypeListedSegments) {
                control.selectedSegmentIndex = choose(index) ?? UISegmentedControl.noSegment
                control.describe()
            }

            @objc func changed(_ sender: PrototypeListedSegments) {
                if sender.selectedSegmentIndex >= 0 { run(sender.selectedSegmentIndex, on: sender) }
            }

            @objc func tapped(_ recognizer: UITapGestureRecognizer) {
                guard let control = recognizer.view as? PrototypeListedSegments, control.isEnabled,
                      let index = control.geometry.reselected(
                          at: Double(recognizer.location(in: control).x), selectedAtTouchDown: selectedAtTouchDown
                      ) else { return }
                run(index, on: control)
            }

            func gestureRecognizer(_ recognizer: UIGestureRecognizer, shouldReceive _: UITouch) -> Bool {
                let index = (recognizer.view as? UISegmentedControl)?.selectedSegmentIndex ?? -1
                selectedAtTouchDown = index < 0 ? nil : index
                return true
            }

            func gestureRecognizer(
                _: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith _: UIGestureRecognizer
            )
                -> Bool
            {
                true
            }

            /// A control refuses a single tap recognizer that isn't its own unless told otherwise.
            func gestureRecognizerShouldBegin(_: UIGestureRecognizer) -> Bool { true }
        }

        func makeCoordinator() -> Coordinator { Coordinator(choose: choose) }

        func makeUIView(context: Context) -> PrototypeListedSegments {
            let view = PrototypeListedSegments()
            view.addTarget(context.coordinator, action: #selector(Coordinator.changed), for: .valueChanged)
            let tap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.tapped))
            tap.cancelsTouchesInView = false
            tap.delegate = context.coordinator
            view.addGestureRecognizer(tap)
            return view
        }

        func updateUIView(_ view: PrototypeListedSegments, context: Context) {
            let coordinator = context.coordinator
            coordinator.choose = choose
            let titles = (node.options ?? []).map(\.label)
            if coordinator.titles != titles {
                coordinator.titles = titles
                view.removeAllSegments()
                for (index, title) in titles.enumerated() {
                    view.insertSegment(withTitle: title, at: index, animated: false)
                }
            }
            view.isEnabled = context.environment.isEnabled
            view.selectedSegmentTintColor = tint
            view.setTitleTextAttributes(text.map { [.foregroundColor: $0] }, for: .normal)
            let index = selected ?? UISegmentedControl.noSegment
            if view.selectedSegmentIndex != index { view.selectedSegmentIndex = index }
            view.list(node) { [weak view, weak coordinator] index in
                if let view { coordinator?.run(index, on: view) }
            }
        }

        func sizeThatFits(_ proposal: ProposedViewSize, uiView: PrototypeListedSegments, context _: Context) -> CGSize? {
            let own = uiView.intrinsicContentSize
            guard let width = proposal.width, width.isFinite else { return own }
            return CGSize(width: width, height: own.height)
        }
    }

    // MARK: Select

    /// The label and a pop-up button that opens the system menu, as a form row does.
    @MainActor
    struct PrototypePlatformSelectView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.isEnabled) private var isEnabled
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let selected = node.selectedOption(state: model.state)
            // Read as written, so an inserted value loses its shield here (#18628).
            let label = node.label.map(PrototypeTextShield.unshield)
            PrototypeSelectRow(spacing: 12) {
                PrototypeSystemPopUp(
                    node: node,
                    model: model,
                    selected: selected,
                    label: node.contentDescription ?? label,
                    tint: palette.themed ? UIColor(ComponentColors(palette: palette).primary) : nil
                )
                if let label {
                    Text(label)
                        .opacity(isEnabled ? 1 : disabledLabelOpacity)
                        .allowsHitTesting(false)
                        .accessibilityHidden(true)
                }
            }
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
        }
    }

    /// The button spans the row, so a tap anywhere in it opens the menu, as in a system form, and its
    /// value sits at the trailing edge. The label lies over the room that leaves.
    private struct PrototypeSelectRow: Layout {
        let spacing: CGFloat

        private func label(_ subviews: Subviews, in width: CGFloat?) -> ProposedViewSize {
            let button = subviews[0].sizeThatFits(.unspecified).width
            return ProposedViewSize(width: width.map { Swift.max(0, $0 - button - spacing) }, height: nil)
        }

        func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
            let button = subviews[0].sizeThatFits(.unspecified)
            let given = proposal.width.flatMap { $0.isFinite ? $0 : nil }
            guard subviews.count > 1 else { return CGSize(width: given ?? button.width, height: Swift.max(44, button.height)) }
            let text = subviews[1].sizeThatFits(label(subviews, in: given))
            return CGSize(
                width: given ?? button.width + spacing + text.width,
                height: Swift.max(44, button.height, text.height)
            )
        }

        func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
            subviews[0].place(at: bounds.origin, proposal: ProposedViewSize(bounds.size))
            guard subviews.count > 1 else { return }
            subviews[1].place(
                at: CGPoint(x: bounds.minX, y: bounds.midY), anchor: .leading, proposal: label(subviews, in: bounds.width)
            )
        }
    }

    /// While its menu is open the whole window takes touches: the menu is a view of the window, often
    /// outside the prototype's own rects, and `PassthroughWindow` would give those touches to the app.
    private final class PrototypePopUpButton: UIButton {
        weak var model: PrototypeModel?
        private let owner = PrototypeHitRectOwner()

        /// The menu opens at the value, not in the middle of the row.
        override func menuAttachmentPoint(for _: UIContextMenuConfiguration) -> CGPoint {
            CGPoint(x: effectiveUserInterfaceLayoutDirection == .rightToLeft ? bounds.minX : bounds.maxX, y: bounds.midY)
        }

        override func contextMenuInteraction(
            _ interaction: UIContextMenuInteraction,
            willDisplayMenuFor configuration: UIContextMenuConfiguration,
            animator: (any UIContextMenuInteractionAnimating)?
        ) {
            super.contextMenuInteraction(interaction, willDisplayMenuFor: configuration, animator: animator)
            model?.consumeDeadTap()
            if let window { model?.hitRects.report(window.bounds, key: "modal.selectMenu", owner: owner) }
        }

        override func contextMenuInteraction(
            _ interaction: UIContextMenuInteraction,
            willEndFor configuration: UIContextMenuConfiguration,
            animator: (any UIContextMenuInteractionAnimating)?
        ) {
            super.contextMenuInteraction(interaction, willEndFor: configuration, animator: animator)
            model?.consumeDeadTap()
            releaseTouches()
        }

        func releaseTouches() {
            model?.hitRects.withdraw(key: "modal.selectMenu", owner: owner)
        }
    }

    private struct PrototypeSystemPopUp: UIViewRepresentable {
        let node: PrototypeNode
        let model: PrototypeModel
        let selected: Int?
        let label: String?
        let tint: UIColor?

        /// What the menu lists; it is rebuilt only when this changes, so an unrelated redraw leaves
        /// an open menu alone.
        struct Menu: Equatable {
            let node: ObjectIdentifier
            let options: [PrototypeOption]
            let selected: Int?
        }

        @MainActor
        final class Coordinator {
            var menu: Menu?
        }

        func makeCoordinator() -> Coordinator { Coordinator() }

        func makeUIView(context _: Context) -> PrototypePopUpButton {
            var configuration = UIButton.Configuration.plain()
            configuration.indicator = .popup
            configuration.titleLineBreakMode = .byTruncatingTail
            let view = PrototypePopUpButton(configuration: configuration)
            view.contentHorizontalAlignment = .trailing
            view.showsMenuAsPrimaryAction = true
            view.preferredMenuElementOrder = .fixed
            return view
        }

        func updateUIView(_ view: PrototypePopUpButton, context: Context) {
            let options = node.options ?? []
            let title = selected.map { options[$0].label } ?? ""
            view.model = model
            view.isEnabled = context.environment.isEnabled
            view.tintColor = tint
            view.configuration?.title = title.isEmpty ? " " : title
            view.accessibilityLabel = label ?? title
            view.accessibilityValue = title
            let menu = Menu(node: ObjectIdentifier(node), options: options, selected: selected)
            guard context.coordinator.menu != menu else { return }
            context.coordinator.menu = menu
            view.menu = UIMenu(children: options.enumerated().map { index, option in
                let action = UIAction(title: option.label, state: index == selected ? .on : .off) { _ in
                    model.activate(.option(node, option))
                }
                action.accessibilityIdentifier = node.partIdentifier(option.value)
                return action
            })
        }

        func sizeThatFits(_ proposal: ProposedViewSize, uiView: PrototypePopUpButton, context _: Context) -> CGSize? {
            let own = uiView.intrinsicContentSize
            guard let width = proposal.width, width.isFinite else { return own }
            return CGSize(width: width, height: Swift.max(own.height, proposal.height.flatMap { $0.isFinite ? $0 : nil } ?? 0))
        }

        static func dismantleUIView(_ view: PrototypePopUpButton, coordinator _: Coordinator) {
            view.releaseTouches()
        }
    }
#endif
