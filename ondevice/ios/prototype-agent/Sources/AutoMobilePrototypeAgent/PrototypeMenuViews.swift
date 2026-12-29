#if canImport(UIKit)
    import SwiftUI

    /// Capture only menu parents and select fields, in the same window coordinate space as the top layer.
    @MainActor
    struct PrototypeMenuBoundsReporter: ViewModifier {
        let node: PrototypeNode
        let model: PrototypeModel
        @State private var frame: CGRect?

        private var needsBounds: Bool {
            node.id != nil || node.type == "select" || ((node.children ?? []) + [node.child].compactMap { $0 })
                .contains { ["menu", "popover"].contains($0.type) }
        }

        func body(content: Content) -> some View {
            content
                .background {
                    if node.id != nil { PrototypeOverlayFocusMarker(anchor: model.focusAnchor(for: node)) }
                }
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { rect in
                    frame = rect
                    if needsBounds { model.menuBounds[ObjectIdentifier(node)] = rect }
                }
                .onChange(of: ObjectIdentifier(node)) { before, _ in
                    model.menuBounds[before] = nil
                    if needsBounds, let frame { model.menuBounds[ObjectIdentifier(node)] = frame }
                }
                .onDisappear { model.menuBounds[ObjectIdentifier(node)] = nil }
        }
    }

    /// A small in-window surface; a bounded scrolling list handles even the largest authored menu.
    @MainActor
    private struct PrototypeMenuSurface<Content: View>: View {
        let model: PrototypeModel
        let anchor: CGRect?
        var identifier: String?
        @ViewBuilder let content: () -> Content
        @Environment(\.prototypePalette) private var palette
        @Environment(\.layoutDirection) private var direction

        var body: some View {
            GeometryReader { proxy in
                let frame = proxy.frame(in: .global)
                let local = anchor.map { $0.offsetBy(dx: -frame.minX, dy: -frame.minY) }
                    ?? CGRect(origin: .zero, size: proxy.size)
                // The system keeps its floating panels off the control and the window's edge.
                let platform = model.spec?.theme?.drawsPlatformInputs == true
                PrototypeMenuPlacement(
                    anchor: platform ? local.insetBy(dx: 0, dy: -8) : local,
                    rightToLeft: direction == .rightToLeft, margin: platform ? 10 : 0
                ) {
                    ViewThatFits(in: .vertical) {
                        VStack(alignment: .leading, spacing: 0, content: content)
                            .padding(.vertical, 8)
                        ScrollView {
                            VStack(alignment: .leading, spacing: 0, content: content)
                                .padding(.vertical, 8)
                        }
                        .scrollIndicators(.hidden)
                    }
                    .environment(\.layoutDirection, direction)
                    .frame(width: min(280, proxy.size.width))
                    .modifier(PrototypeFloatingSurface(model: model, radius: 8, platformRadius: 24))
                    .accessibilityElement(children: .contain)
                    .prototypeIdentifier(identifier)
                    .contentShape(Rectangle())
                    .onTapGesture { model.consumeDeadTap() } // Surface padding consumes without dismissing.
                }
                .environment(\.layoutDirection, .leftToRight)
            }
        }
    }

    private struct PrototypeMenuPlacement: Layout {
        let anchor: CGRect
        let rightToLeft: Bool
        var margin: CGFloat = 0

        func sizeThatFits(proposal: ProposedViewSize, subviews _: Subviews, cache _: inout ()) -> CGSize {
            proposal.replacingUnspecifiedDimensions()
        }

        func placeSubviews(in window: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
            let bounds = window.insetBy(dx: margin, dy: margin)
            for subview in subviews {
                let proposal = ProposedViewSize(width: min(280, bounds.width), height: bounds.height)
                let size = subview.sizeThatFits(proposal)
                let origin = PrototypeMenus.origin(
                    anchor: anchor.offsetBy(dx: -margin, dy: -margin),
                    surface: size,
                    window: bounds.size,
                    rightToLeft: rightToLeft
                )
                subview.place(
                    at: CGPoint(x: bounds.minX + origin.x, y: bounds.minY + origin.y),
                    anchor: .topLeading,
                    proposal: proposal
                )
            }
        }
    }

    @MainActor
    struct PrototypeMenuOverlay: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let parent = model.spec?.root.menuParent(of: node, data: model.spec?.data)
            ZStack {
                Color.clear.contentShape(Rectangle())
                    .onTapGesture { model.closeModal(node) }
                    .accessibilityHidden(true)
                PrototypeMenuSurface(
                    model: model,
                    anchor: parent.flatMap { model.menuBounds[ObjectIdentifier($0)] },
                    identifier: node.identifier
                ) {
                    PrototypeMenuView(node: node, model: model)
                }
            }
        }
    }

    @MainActor
    struct PrototypeMenuView: View {
        let node: PrototypeNode
        let model: PrototypeModel
        /// Between the node's tag and an entry's index: `menu.` for a split button's entries.
        var part = ""
        var picked: () -> Void = {}
        @Environment(\.prototypePalette) private var palette

        var body: some View {
            ForEach(Array((node.menuItems ?? []).enumerated()), id: \.offset) { index, item in
                switch item {
                case .divider:
                    Divider().accessibilityHidden(true)
                case let .item(entry):
                    Button {
                        picked()
                        model.activate(.menuItem(node, entry))
                    } label: {
                        HStack(spacing: 12) {
                            if let symbol = prototypeSymbol(entry.icon) {
                                PrototypeGlyph(symbol: symbol).accessibilityHidden(true)
                            }
                            Text(entry.label)
                            Spacer(minLength: 8)
                            if let trailing = entry.trailingText { Text(trailing).foregroundColor(.secondary) }
                        }
                        .padding(.horizontal, 16)
                        .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundColor(ComponentColors(palette: palette).content)
                    .disabled(entry.enabled == false)
                    .opacity(entry.enabled == false ? 0.38 : 1)
                    .accessibilityLabel(entry.label)
                    .prototypeIdentifier(node.partIdentifier(part + String(index)))
                }
            }
        }
    }

    /// The child under the system's context menu: a long press lifts the child and lists the entries.
    @MainActor
    struct PrototypeContextMenuView: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            if let child = node.child {
                NodeView(node: child, model: model)
                    .contentShape(Rectangle())
                    .contextMenu {
                        ForEach(Array((node.menuItems ?? []).enumerated()), id: \.offset) { index, item in
                            switch item {
                            case .divider: Divider()
                            case let .item(entry): button(entry, index: index)
                            }
                        }
                    }
            }
        }

        private func button(_ entry: PrototypeMenuEntry, index: Int) -> some View {
            Button { model.activate(.menuItem(node, entry)) } label: {
                // The system draws a second text as the entry's subtitle.
                Text(entry.label)
                if let trailing = entry.trailingText { Text(trailing) }
                if let symbol = prototypeSymbol(entry.icon) { Image(systemName: symbol) }
            }
            .disabled(entry.enabled == false)
            .prototypeIdentifier(node.partIdentifier(String(index)))
        }
    }

    /// A window at least this wide anchors a popover to its parent; a narrower one draws a sheet.
    let prototypePopoverMinWidth: CGFloat = 600

    /// A popover beside its parent, in a wide window.
    @MainActor
    struct PrototypePopoverOverlay: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let parent = model.spec?.root.menuParent(of: node, data: model.spec?.data)
            let platform = model.spec?.theme?.drawsPlatformInputs == true
            ZStack {
                Color.clear.contentShape(Rectangle())
                    .onTapGesture { model.closeModal(node) }
                    .accessibilityHidden(true)
                PrototypeMenuSurface(
                    model: model,
                    anchor: parent.flatMap { model.menuBounds[ObjectIdentifier($0)] },
                    identifier: node.identifier
                ) {
                    if let child = node.child {
                        NodeView(node: child, model: model)
                            .padding(.horizontal, 16)
                            .frame(maxWidth: platform ? .infinity : nil, alignment: .leading)
                            .padding(.vertical, platform ? 8 : 0)
                    }
                }
            }
        }
    }

    @MainActor
    struct PrototypeSelectView: View {
        let node: PrototypeNode
        let model: PrototypeModel
        @Environment(\.prototypePalette) private var palette

        var body: some View {
            let value = node.stateKey.flatMap { model.state[$0]?.stringValue }
            let selected = node.options?.first { $0.value == value }?.label ?? ""
            // Read as written, so an inserted value loses its shield here (#18628).
            let fieldLabel = node.label.map(PrototypeTextShield.unshield)
            Button {
                model.consumeDeadTap()
                model.expandedSelect = model.expandedSelect === node ? nil : node
            } label: {
                HStack {
                    VStack(alignment: .leading, spacing: 4) {
                        if let fieldLabel { Text(fieldLabel).font(.caption).foregroundColor(.secondary) }
                        Text(selected.isEmpty ? " " : selected)
                    }
                    Spacer(minLength: 12)
                    if let symbol = prototypeSymbol("expand_more") {
                        PrototypeGlyph(symbol: symbol).accessibilityHidden(true)
                    }
                }
                .padding(12)
                .frame(minHeight: 48)
                .background(ComponentColors(palette: palette).surfaceHigh)
                .overlay(RoundedRectangle(cornerRadius: 4).stroke(ComponentColors(palette: palette).outline))
            }
            .buttonStyle(.plain)
            .accessibilityLabel(node.contentDescription ?? fieldLabel ?? selected)
            .accessibilityValue(selected)
        }
    }

    @MainActor
    struct PrototypeSelectOverlay: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            ZStack {
                Color.clear.contentShape(Rectangle())
                    .onTapGesture {
                        model.consumeDeadTap()
                        model.expandedSelect = nil
                    }
                    .accessibilityHidden(true)
                PrototypeMenuSurface(model: model, anchor: model.menuBounds[ObjectIdentifier(node)]) {
                    ForEach(Array((node.options ?? []).enumerated()), id: \.offset) { _, option in
                        Button {
                            model.expandedSelect = nil
                            model.activate(.option(node, option))
                        } label: {
                            Text(option.label)
                                .padding(.horizontal, 16)
                                .frame(maxWidth: .infinity, minHeight: 48, alignment: .leading)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(
                            node.stateKey.flatMap { model.state[$0]?.stringValue } == option
                                .value ? .isSelected : []
                        )
                        .prototypeIdentifier(node.partIdentifier(option.value))
                    }
                }
            }
        }
    }
#endif
