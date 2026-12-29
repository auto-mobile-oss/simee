#if canImport(UIKit)
    import SwiftUI
    import UIKit

    // The dialog, the menu and the sheet under `design: platform` (#4074).

    /// A `menu` as the system's own, opened from an invisible button over its parent, so it has the
    /// system's placement, scrolling and dismissal.
    @available(iOS 17.4, *)
    @MainActor
    struct PrototypePlatformMenuOverlay: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let parent = model.spec?.root.menuParent(of: node, data: model.spec?.data)
            GeometryReader { proxy in
                let frame = proxy.frame(in: .global)
                let anchor = parent.flatMap { model.menuBounds[ObjectIdentifier($0)] }
                    .map { $0.offsetBy(dx: -frame.minX, dy: -frame.minY) } ?? CGRect(origin: .zero, size: proxy.size)
                PrototypeSystemMenu(node: node, model: model)
                    .frame(width: Swift.max(anchor.width, 1), height: Swift.max(anchor.height, 1))
                    .position(x: anchor.midX, y: anchor.midY)
                    .environment(\.layoutDirection, .leftToRight)
            }
        }
    }

    /// Opens its menu as soon as it is in a window, and reports the menu's end once.
    @available(iOS 17.4, *)
    private final class PrototypeMenuAnchorButton: UIButton {
        var onEnd: (() -> Void)?
        private var opened = false

        override func didMoveToWindow() {
            super.didMoveToWindow()
            guard window != nil, !opened else { return }
            // The first layout has to be done: the menu opens at the button's place.
            FrameWaiter.nextFrame { [weak self] in
                guard let self, window != nil, !opened else { return }
                opened = true
                performPrimaryAction()
            }
        }

        override func contextMenuInteraction(
            _ interaction: UIContextMenuInteraction,
            willEndFor configuration: UIContextMenuConfiguration,
            animator: (any UIContextMenuInteractionAnimating)?
        ) {
            super.contextMenuInteraction(interaction, willEndFor: configuration, animator: animator)
            // After the chosen entry's handler, which closes the node itself.
            if let animator { animator.addCompletion { [weak self] in self?.end() } } else { end() }
        }

        private func end() {
            let report = onEnd
            onEnd = nil
            report?()
        }

        func close() {
            onEnd = nil
            contextMenuInteraction?.dismissMenu()
        }
    }

    @available(iOS 17.4, *)
    private struct PrototypeSystemMenu: UIViewRepresentable {
        let node: PrototypeNode
        let model: PrototypeModel

        @MainActor
        final class Coordinator {
            var node: ObjectIdentifier?
        }

        func makeCoordinator() -> Coordinator { Coordinator() }

        func makeUIView(context _: Context) -> PrototypeMenuAnchorButton {
            let view = PrototypeMenuAnchorButton()
            view.showsMenuAsPrimaryAction = true
            view.preferredMenuElementOrder = .fixed
            view.isAccessibilityElement = false
            return view
        }

        func updateUIView(_ view: PrototypeMenuAnchorButton, context: Context) {
            // Rebuilt only for a changed node, so an unrelated redraw leaves the open menu alone.
            guard context.coordinator.node != ObjectIdentifier(node) else { return }
            context.coordinator.node = ObjectIdentifier(node)
            let menu = menu()
            view.menu = menu
            view.contextMenuInteraction?.updateVisibleMenu { _ in menu }
            view.onEnd = { model.closeModal(node) }
        }

        private func menu() -> UIMenu {
            let sections = node.menuSections.map { section in
                section.map { index, entry in
                    let action = UIAction(
                        title: entry.label,
                        subtitle: entry.trailingText,
                        image: prototypeSymbol(entry.icon).flatMap { UIImage(systemName: $0) },
                        attributes: entry.enabled == false ? .disabled : []
                    ) { _ in model.activate(.menuItem(node, entry)) }
                    action.accessibilityIdentifier = node.partIdentifier(String(index))
                    return action
                }
            }
            if sections.count == 1 { return UIMenu(children: sections[0]) }
            return UIMenu(children: sections.map { UIMenu(options: .displayInline, children: $0) })
        }

        static func dismantleUIView(_ view: PrototypeMenuAnchorButton, coordinator _: Coordinator) {
            view.close()
        }
    }

    /// A dialog laid out as the system's alert. It isn't one: `UIAlertController` takes no content of
    /// the spec's and gives its buttons no identifiers.
    @MainActor
    struct PrototypePlatformDialogView: View {
        @Environment(\.prototypePalette) private var palette
        private var colors: ComponentColors { ComponentColors(palette: palette) }
        let node: PrototypeNode
        let model: PrototypeModel
        let title: String
        let text: String?

        /// iOS 26 gave alerts leading text and capsule buttons on glass.
        private var modern: Bool { if #available(iOS 26, *) { true } else { false } }

        var body: some View {
            let parts = node.dialogParts(title: title, text: text)
            VStack(spacing: 0) {
                VStack(alignment: modern ? .leading : .center, spacing: modern ? 8 : 4) {
                    if let symbol = prototypeSymbol(node.icon) {
                        PrototypeGlyph(symbol: symbol).font(.title2).frame(maxWidth: .infinity)
                    }
                    ForEach(Array(parts.enumerated()), id: \.offset) { _, part in
                        switch part {
                        case let .title(title):
                            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
                        case let .text(text):
                            Text(text).font(modern ? .subheadline : .footnote)
                                .foregroundColor(modern ? colors.contentVariant : colors.content)
                        case .content:
                            PrototypeDialogContent(node: node, model: model, title: title, text: text)
                        case .button:
                            EmptyView()
                        }
                    }
                }
                .multilineTextAlignment(modern ? .leading : .center)
                .frame(maxWidth: .infinity, alignment: modern ? .leading : .center)
                .padding(.horizontal, modern ? 22 : 16)
                .padding(.vertical, modern ? 20 : 19)
                buttons(parts)
            }
            .frame(maxWidth: node.child == nil ? (modern ? 300 : 270) : 340)
            .background { surface }
            .clipShape(RoundedRectangle(cornerRadius: modern ? 34 : 14, style: .continuous))
            .accessibilityElement(children: .contain)
            .padding(24)
        }

        /// A tap on it runs the dialog's own `onTap` and never reaches the scrim.
        @ViewBuilder
        private var surface: some View {
            let shape = RoundedRectangle(cornerRadius: modern ? 34 : 14, style: .continuous)
            Group {
                if model.spec?.theme?.colors != nil {
                    shape.fill(colors.surfaceHigh)
                } else if #available(iOS 26, *) {
                    Color.clear.glassEffect(.regular, in: shape)
                } else {
                    shape.fill(.regularMaterial)
                }
            }
            .contentShape(Rectangle())
            .onTapGesture { model.run(node.onTap ?? []) }
            .accessibilityHidden(true)
        }

        /// Side by side, or one above the other with the confirming one first when the labels are long.
        @ViewBuilder
        private func buttons(_ parts: [PrototypeDialogPart]) -> some View {
            let shown = parts.filter { if case .button = $0 { true } else { false } }
            if !shown.isEmpty {
                let spacing: CGFloat = modern ? 8 : 0
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: spacing) {
                        ForEach(Array(shown.enumerated()), id: \.offset) { index, part in
                            if index > 0, !modern { Divider().accessibilityHidden(true) }
                            button(part)
                        }
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    VStack(spacing: spacing) {
                        ForEach(Array(shown.reversed().enumerated()), id: \.offset) { index, part in
                            if index > 0, !modern { Divider().accessibilityHidden(true) }
                            button(part)
                        }
                    }
                }
                .padding(modern ? 14 : 0)
                .padding(.top, modern ? -14 : 0)
                .overlay(alignment: .top) { if !modern { Divider().accessibilityHidden(true) } }
            }
        }

        @ViewBuilder
        private func button(_ part: PrototypeDialogPart) -> some View {
            if case let .button(name, label, identifier) = part {
                let confirms = name == "confirm"
                Button {
                    if let button = confirms ? node.confirm : node.dismiss { model.activate(.modalButton(node, button)) }
                } label: {
                    Text(label)
                        .fontWeight(confirms ? .semibold : .regular)
                        .lineLimit(1)
                        .foregroundColor(modern ? (confirms ? colors.onPrimary : colors.content) : colors.primary)
                        .padding(.horizontal, 8)
                        .frame(maxWidth: .infinity, minHeight: modern ? 48 : 44)
                        .background {
                            if modern { Capsule().fill(confirms ? colors.primary : Color(UIColor.tertiarySystemFill)) }
                        }
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .prototypeIdentifier(identifier)
            }
        }
    }

    /// A `bottomSheet` that looks and moves like the system's. It isn't a presented one: UIKit would put
    /// that above every other layer, so a dialog opened from the sheet and the host's dismiss control
    /// would end up behind it.
    @MainActor
    struct PrototypePlatformSheetView: View {
        let node: PrototypeNode
        let child: PrototypeNode
        let model: PrototypeModel
        @Environment(\.prototypePalette) private var palette
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        @Environment(\.horizontalSizeClass) private var sizeClass
        @State private var settledHeight: Double?
        /// The height a `fitted` card gave itself.
        @State private var fittedHeight = 0.0
        @GestureState private var drag = 0.0

        private static let space = "prototypePlatformSheet"

        /// Since iOS 26 a sheet below its full height floats on glass, inset from the edges.
        private var modern: Bool { if #available(iOS 26, *) { true } else { false } }

        /// A full-height sheet ends below the status bar, unless the window or its bar already does.
        private var topSpace: Double {
            guard let window = model.spec?.window else { return 0 }
            let chrome = PrototypeHostChrome(placementType: window.placement.type, chrome: window.chrome)
            return chrome.escape ? Double(model.safeInsets.top) : 0
        }

        private var settling: Animation? {
            let motion = PrototypeMotion(specMotion: model.spec?.motion, reduceMotion: reduceMotion)
            return motion.spatial && !PrototypeRecordingMode.current.enabled ? .snappy(duration: 0.35) : nil
        }

        var body: some View {
            GeometryReader { proxy in
                let card = PrototypePlatformSheetCard(
                    sizing: node.ios?.sheet?.sizing, regularWidth: sizeClass == .regular,
                    detents: node.detents?.count ?? 0,
                    window: (Double(proxy.size.width), Double(proxy.size.height))
                )
                let fitted = card != nil && card?.width == nil
                let container = card?.height ?? Swift.max(Double(proxy.size.height) - topSpace, 0)
                let heights = fitted
                    ? [fittedHeight] : prototypeSheetHeights(detents: node.detents ?? [], containerHeight: container)
                let current = settledHeight ?? heights.first
                let dragged = card.flatMap { _ in
                    current.map { prototypePlatformSheetCardDrag(heights: heights, current: $0, drag: drag) }
                }
                let shown = dragged?.height ?? current.map { Swift.min(Swift.max($0 - drag, 0), container) }
                let inset = card != nil ? 0
                    : CGFloat(prototypePlatformSheetInset(height: shown, container: container, floats: modern))
                ZStack(alignment: .bottom) {
                    if let scrim = palette.sheetScrim(node.scrim).map({ Color($0) }) {
                        scrim
                            .ignoresSafeArea()
                            .contentShape(Rectangle())
                            .onTapGesture { model.closeModal(node) }
                            .accessibilityHidden(true)
                    }
                    PrototypeSheetContentLayout(
                        fitting: fitted ? CGSize(width: Swift.max(proxy.size.width - 16, 0), height: container) : nil
                    ) {
                        VStack(spacing: 8) {
                            if node.dragHandle ?? true {
                                Capsule().fill(palette.sheetHandle.map { Color($0) } ?? Color(UIColor.tertiaryLabel))
                                    .frame(width: 36, height: 5).padding(.top, 5)
                                    .accessibilityHidden(true)
                            }
                            NodeView(node: child, model: model)
                        }
                    }
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
                        if fitted { fittedHeight = Double(height) }
                    }
                    .frame(maxWidth: fitted ? nil : card?.width.map { CGFloat($0) } ?? .infinity)
                    .frame(
                        height: fitted ? nil : shown.map { Swift.max(CGFloat($0) - inset, 0) }, alignment: .top
                    )
                    .modifier(PrototypePlatformSheetSurface(
                        floating: card == nil ? inset > 0 : !fitted && (shown ?? container) < container,
                        card: card != nil,
                        color: model.spec?.theme?.colors == nil ? nil : palette.sheetSurface.map { Color($0) }
                    ))
                    .contentShape(Rectangle())
                    .gesture(dragging(heights: heights, current: current), including: heights.isEmpty ? .subviews : .all)
                    .padding([.horizontal, .bottom], inset)
                    .offset(y: dragged?.offset ?? 0)
                    .padding(.bottom, fitted
                        ? Swift.max((proxy.size.height - fittedHeight) / 2, 0) : CGFloat(card?.bottom ?? 0))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
                .coordinateSpace(name: Self.space)
                .onChange(of: heights) { _, _ in settledHeight = nil }
                .animation(settling, value: settledHeight)
                .animation(drag == 0 ? settling : nil, value: drag == 0)
            }
        }

        private func dragging(heights: [Double], current: Double?) -> some Gesture {
            DragGesture(coordinateSpace: .named(Self.space))
                .updating($drag) { value, drag, _ in drag = Double(value.translation.height) }
                .onEnded { value in
                    guard let current else { return }
                    if let height = settlePrototypeSheet(
                        heights: heights, current: current, drag: Double(value.translation.height),
                        dismissOnSwipe: node.dismissOnSwipe ?? true
                    ) {
                        settledHeight = height
                    } else {
                        model.closeModal(node)
                    }
                }
        }
    }

    /// The sheet's content, over the whole of its frame; with `fitting`, as large as it wants to be and no
    /// larger than that.
    private struct PrototypeSheetContentLayout: Layout {
        let fitting: CGSize?

        func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
            guard let content = subviews.first else { return .zero }
            guard let fitting else {
                let size = content.sizeThatFits(ProposedViewSize(width: proposal.width, height: proposal.height))
                return CGSize(width: proposal.width ?? size.width, height: size.height)
            }
            var size = content.sizeThatFits(.unspecified)
            if size.width > fitting.width {
                size = content.sizeThatFits(ProposedViewSize(width: fitting.width, height: nil))
            }
            return CGSize(width: Swift.min(size.width, fitting.width), height: Swift.min(size.height, fitting.height))
        }

        func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
            subviews.first?.place(
                at: CGPoint(x: bounds.midX, y: bounds.minY), anchor: .top, proposal: ProposedViewSize(bounds.size)
            )
        }
    }

    /// The sheet's fill and shape: glass while it floats, opaque with its bottom off the screen at full
    /// height and before iOS 26. A `card` is round at every corner, and glass only below its full height.
    /// `color`, the surface of a theme with colors, stands in for both.
    @MainActor
    private struct PrototypePlatformSheetSurface: ViewModifier {
        let floating: Bool
        let card: Bool
        let color: Color?

        private var shape: AnyShape {
            if card {
                if #available(iOS 26, *) { return AnyShape(RoundedRectangle(cornerRadius: 34, style: .continuous)) }
                return AnyShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
            }
            if #available(iOS 26, *) {
                let top = Edge.Corner.Style.fixed(34)
                return floating
                    // The bottom corners follow the display's.
                    ? AnyShape(ConcentricRectangle(corners: .concentric(minimum: top), isUniform: false))
                    : AnyShape(UnevenRoundedRectangle(
                        topLeadingRadius: 34, topTrailingRadius: 34, style: .continuous
                    ))
            }
            return AnyShape(UnevenRoundedRectangle(topLeadingRadius: 10, topTrailingRadius: 10, style: .continuous))
        }

        func body(content: Content) -> some View {
            content
                .background {
                    if let color {
                        color
                    } else if #available(iOS 26, *), floating {
                        Color.clear.glassEffect(.regular, in: shape)
                    } else {
                        Color(UIColor.systemBackground)
                    }
                }
                .clipShape(shape)
        }
    }

    // MARK: Snackbar, floating surface

    /// Behind a menu, a popover or a snackbar: Material's surface, or the system's glass (a blur before
    /// iOS 26) for a theme without colors.
    @MainActor
    struct PrototypeFloatingSurface: ViewModifier {
        @Environment(\.prototypePalette) private var palette
        let model: PrototypeModel
        let radius: CGFloat
        let platformRadius: CGFloat

        func body(content: Content) -> some View {
            let platform = model.spec?.theme?.drawsPlatformInputs == true
            let shape = RoundedRectangle(
                cornerRadius: platform ? platformRadius : radius, style: platform ? .continuous : .circular
            )
            if !platform || model.spec?.theme?.colors != nil {
                content.background(ComponentColors(palette: palette).surfaceHigh)
                    .clipShape(shape)
                    .shadow(color: .black.opacity(0.2), radius: platform ? 12 : 3)
            } else if #available(iOS 26, *) {
                content.clipShape(shape).glassEffect(.regular, in: shape)
            } else {
                content.background(.regularMaterial).clipShape(shape).shadow(color: .black.opacity(0.2), radius: 12)
            }
        }
    }

    /// iOS has no snackbar: a floating panel, as the system puts its short notices in.
    @MainActor
    struct PrototypePlatformSnackbarView: View {
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel
        let text: String

        var body: some View {
            let colors = ComponentColors(palette: palette)
            HStack(spacing: 12) {
                Text(text)
                    .font(.subheadline)
                    .foregroundColor(colors.content)
                    .frame(maxWidth: .infinity, alignment: .leading)
                if let action = node.action {
                    Button { model.activate(.modalButton(node, action)) } label: {
                        Text(action.label).font(.subheadline.weight(.semibold))
                            .foregroundColor(colors.primary)
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .prototypeIdentifier(node.partIdentifier("action"))
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 4)
            .frame(minHeight: 52)
            .modifier(PrototypeFloatingSurface(model: model, radius: 4, platformRadius: 26))
            .padding(16)
        }
    }
#endif
