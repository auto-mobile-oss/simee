#if canImport(UIKit)
    import SwiftUI
    import UIKit

    // The dialog and the menu under `design: platform` (#4074).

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
                if palette.themed {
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
#endif
