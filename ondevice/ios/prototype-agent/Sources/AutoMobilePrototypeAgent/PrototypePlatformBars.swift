#if canImport(UIKit)
    import SwiftUI
    import UIKit

    // The bars under `theme.design: platform` (#4074): UIKit's tab bar for `tabBar` and `bottomNav`, and
    // its navigation bar for `topAppBar`. Labels, identifiers and actions are those of the Material
    // drawing, and so is how a bar follows its scroll.

    // MARK: Tab bar

    /// `bottomNav` keeps clear of the home indicator itself (`insets`); a `tabBar` leaves that to its style.
    @MainActor
    struct PrototypePlatformTabBarView: View {
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel
        let selection: @MainActor () -> Int
        let showsLabels: Bool
        let insets: PrototypeSafeInsets
        /// Device pictures the items name, by id, once read.
        @State private var pictures: [String: UIImage] = [:]

        private var files: [String: URL] {
            var files: [String: URL] = [:]
            for id in (node.items ?? []).compactMap({ $0.image?.value(dark: palette.dark) }) {
                files[id] = model.deviceMedia?.picture(id)
            }
            return files
        }

        private func image(_ item: NavItem) -> UIImage? {
            let known = Set(model.assets.keys).union(pictures.keys)
            switch item.visual(dark: palette.dark, available: known) {
            case let .image(id): return (model.assets[id] ?? pictures[id]).map(Self.icon)
            case let .icon(name): return prototypeSymbol(name).flatMap { UIImage(systemName: $0) }
            case .placeholder: return Self.placeholder
            case .absent: return nil
            }
        }

        var body: some View {
            VStack(spacing: 0) {
                if let accessory = node.child {
                    PrototypeBottomAccessoryView(node: accessory, model: model)
                        .padding(.leading, insets.left)
                        .padding(.trailing, insets.right)
                }
                tabs
            }
            .task(id: files) {
                for (id, file) in files {
                    if let image = await PrototypeMediaPictures.load(file) { pictures[id] = image }
                }
            }
        }

        private var tabs: some View {
            let items = (node.items ?? []).map {
                PrototypeSystemTabBar.Item(label: $0.label, image: image($0), showsLabel: showsLabels)
            }
            return Group {
                if #available(iOS 26, *), let search = node.searchTab {
                    // Both start at the top of the bar's frame, as UIKit's glass does.
                    HStack(alignment: .top, spacing: 0) {
                        bar(Array(items.prefix(search)))
                            .frame(maxWidth: PrototypeSearchTab.barWidth(tabs: search))
                        Spacer(minLength: 0)
                        PrototypeSearchTab(
                            item: items[search],
                            selected: selection() == search,
                            tint: palette.themed ? palette.navSelected.map { Color($0) } : nil
                        ) { choose(search) }
                            .padding(.trailing, PrototypeSearchTab.edge)
                    }
                } else {
                    bar(items)
                }
            }
            .padding(.leading, insets.left)
            .padding(.trailing, insets.right)
            .padding(.top, insets.top)
            .padding(.bottom, insets.bottom)
        }

        private func choose(_ index: Int) {
            model.select(index: index, pager: node.pager, key: node.stateKey, then: node.onTap ?? [])
        }

        private func bar(_ items: [PrototypeSystemTabBar.Item]) -> some View {
            PrototypeSystemTabBar(
                items: items,
                selected: selection(),
                tint: palette.themed ? palette.navSelected.map { UIColor(Color($0)) } : nil,
                select: { index in
                    choose(index)
                    return selection()
                },
                touched: { model.consumeDeadTap() }
            )
        }

        /// 24 pt, the size of the Material drawing's pictures, in its own colours.
        private static func icon(_ image: UIImage) -> UIImage {
            let side = 24.0
            let scale = Swift.min(side / Swift.max(image.size.width, 1), side / Swift.max(image.size.height, 1))
            let size = CGSize(width: image.size.width * scale, height: image.size.height * scale)
            return UIGraphicsImageRenderer(size: CGSize(width: side, height: side)).image { _ in
                image.draw(in: CGRect(
                    x: (side - size.width) / 2, y: (side - size.height) / 2, width: size.width, height: size.height
                ))
            }.withRenderingMode(.alwaysOriginal)
        }

        private static let placeholder = UIGraphicsImageRenderer(size: CGSize(width: 24, height: 24)).image {
            UIColor.gray.withAlphaComponent(0.3).setFill()
            $0.fill(CGRect(x: 0, y: 0, width: 24, height: 24))
        }.withRenderingMode(.alwaysOriginal)
    }

    /// The node above the tabs (`ios.bottomAccessory`), on glass of its own since iOS 26 and on the bar's
    /// material before. UIKit draws one only for a `UITabBarController`, which would own the whole screen.
    @MainActor
    private struct PrototypeBottomAccessoryView: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let content = NodeView(node: node, model: model).frame(maxWidth: .infinity, minHeight: 48)
            if #available(iOS 26, *) {
                content
                    .clipShape(Capsule())
                    .glassEffect(.regular, in: Capsule())
                    .padding(.horizontal, 21)
                    .padding(.bottom, 8)
            } else {
                content.background(.bar)
            }
        }
    }

    /// The search tab, which iOS 26 sets apart from the others in a circle of its own. UIKit does that
    /// only for the tabs of a `UITabBarController`, which would own the whole screen.
    @available(iOS 26, *)
    @MainActor
    private struct PrototypeSearchTab: View {
        /// The gap UIKit leaves between a tab bar's glass and the bar's edge.
        static let edge = 21.0
        private static let side = 62.0

        /// As wide as UIKit makes the glass around this many tabs; the rest is left free.
        static func barWidth(tabs: Int) -> CGFloat { 2 * edge + 92 * Double(tabs) }

        let item: PrototypeSystemTabBar.Item
        let selected: Bool
        let tint: Color?
        let choose: @MainActor () -> Void

        var body: some View {
            Button(action: choose) {
                glyph
                    .foregroundStyle(selected ? tint ?? .accentColor : .primary)
                    .frame(width: Self.side, height: Self.side)
                    .background {
                        if selected { Circle().fill(Color(UIColor.tertiarySystemFill)).padding(4) }
                    }
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .glassEffect(.regular.interactive(), in: Circle())
            .accessibilityLabel(item.label)
            .accessibilityAddTraits(selected ? .isSelected : [])
        }

        /// A symbol at the size of the bar's own, in the tab's color; a picture as it is.
        private var glyph: Image {
            let image = item.image ?? UIImage(systemName: "magnifyingglass") ?? UIImage()
            guard image.isSymbolImage else { return Image(uiImage: image) }
            let size = UIImage.SymbolConfiguration(pointSize: 18, weight: .medium, scale: .large)
            return Image(uiImage: image.applyingSymbolConfiguration(size) ?? image).renderingMode(.template)
        }
    }

    private struct PrototypeSystemTabBar: UIViewRepresentable {
        struct Item: Equatable {
            let label: String
            let image: UIImage?
            let showsLabel: Bool
        }

        let items: [Item]
        let selected: Int
        let tint: UIColor?
        /// Asks for the item and answers which one is selected afterwards.
        let select: @MainActor (Int) -> Int
        /// A tap anywhere on the bar, on an item or beside them.
        let touched: @MainActor () -> Void

        @MainActor
        final class Coordinator: NSObject, UITabBarDelegate, UIGestureRecognizerDelegate {
            var items: [Item] = []
            var select: @MainActor (Int) -> Int
            var touched: @MainActor () -> Void
            init(select: @escaping @MainActor (Int) -> Int, touched: @escaping @MainActor () -> Void) {
                self.select = select
                self.touched = touched
            }

            @objc func tapped() { touched() }

            func gestureRecognizer(
                _: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith _: UIGestureRecognizer
            ) -> Bool { true }

            /// UIKit reports a tap on the selected item too, which runs the node's `onTap` as well.
            func tabBar(_ bar: UITabBar, didSelect item: UITabBarItem) {
                let stored = select(item.tag)
                // A refused change puts the bar back.
                if stored != item.tag { bar.selectedItem = bar.items?.first { $0.tag == stored } }
            }
        }

        func makeCoordinator() -> Coordinator { Coordinator(select: select, touched: touched) }

        func makeUIView(context: Context) -> UITabBar {
            let bar = UITabBar()
            bar.delegate = context.coordinator
            let tap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.tapped))
            tap.cancelsTouchesInView = false
            tap.delegate = context.coordinator
            bar.addGestureRecognizer(tap)
            return bar
        }

        func updateUIView(_ bar: UITabBar, context: Context) {
            let coordinator = context.coordinator
            coordinator.select = select
            coordinator.touched = touched
            bar.tintColor = tint
            if coordinator.items != items || bar.items == nil {
                coordinator.items = items
                bar.setItems(items.enumerated().map { index, item in
                    // Without a title UIKit names the tab after its image. A copy: symbol images are shared.
                    let image = item.image?.withRenderingMode(item.image?.renderingMode ?? .automatic)
                    image?.accessibilityLabel = item.label
                    let entry = UITabBarItem(title: item.showsLabel ? item.label : nil, image: image, tag: index)
                    entry.accessibilityLabel = item.label
                    return entry
                }, animated: false)
            }
            let current = bar.items?.first { $0.tag == selected }
            if bar.selectedItem !== current { bar.selectedItem = current }
        }

        func sizeThatFits(_ proposal: ProposedViewSize, uiView bar: UITabBar, context _: Context) -> CGSize? {
            let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? bar.intrinsicContentSize.width
            let own = bar.sizeThatFits(CGSize(width: width, height: 0))
            // The window's own inset is ours to add, never the bar's.
            return CGSize(width: width, height: Swift.max(49, own.height - bar.safeAreaInsets.bottom))
        }
    }

    // MARK: Navigation bar

    /// A navigation bar with the title inline or large. iOS has these two, so `medium` is large as well.
    @MainActor
    struct PrototypePlatformNavigationBarView: View {
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?
        let title: String

        var body: some View {
            let fraction = model.barScroll(node).collapse(
                node.onScroll,
                extent: PrototypeBarScrollState.extent(variant: node.variant, behavior: node.onScroll),
                reduced: reduceMotion || model.spec?.motion == "none"
            )
            let colors = ComponentColors(palette: palette)
            let content = colors.authored(style?.color)
            PrototypeSystemNavigationBar(
                node: node,
                model: model,
                title: title,
                large: node.largeNavigationTitle && !(node.onScroll == "exitUntilCollapsed" && fraction >= 1),
                titleColor: (content ?? (palette.themed ? colors.content : nil)).map { UIColor($0) },
                tint: (content ?? (palette.themed ? colors.primary : nil)).map { UIColor($0) },
                fill: style?.hasAuthoredFill ?? false ? .clear : palette.themed ? UIColor(colors.surface) : nil
            )
            .modifier(PrototypeBarClip(fraction: node.onScroll == "enterAlways" ? fraction : 0))
        }
    }

    private struct PrototypeSystemNavigationBar: UIViewRepresentable {
        let node: PrototypeNode
        let model: PrototypeModel
        let title: String
        let large: Bool
        let titleColor: UIColor?
        let tint: UIColor?
        /// Behind the bar: nil for the system's own background.
        let fill: UIColor?

        @MainActor
        final class Coordinator {
            var node: ObjectIdentifier?
        }

        func makeCoordinator() -> Coordinator { Coordinator() }

        func makeUIView(context _: Context) -> UINavigationBar {
            let bar = UINavigationBar()
            bar.setItems([UINavigationItem()], animated: false)
            return bar
        }

        func updateUIView(_ bar: UINavigationBar, context: Context) {
            guard let item = bar.topItem else { return }
            item.title = title
            bar.prefersLargeTitles = large
            item.largeTitleDisplayMode = large ? .always : .never
            bar.tintColor = tint
            let appearance = UINavigationBarAppearance()
            if let fill {
                appearance.configureWithTransparentBackground()
                appearance.backgroundColor = fill
            } else {
                appearance.configureWithDefaultBackground()
            }
            if let titleColor {
                appearance.titleTextAttributes[.foregroundColor] = titleColor
                appearance.largeTitleTextAttributes[.foregroundColor] = titleColor
            }
            bar.standardAppearance = appearance
            bar.scrollEdgeAppearance = appearance
            guard context.coordinator.node != ObjectIdentifier(node) else { return }
            context.coordinator.node = ObjectIdentifier(node)
            item.leftBarButtonItem = node.navigationIcon.map { button($0, part: "navigation") }
            // UIKit lists the trailing buttons from the edge inwards.
            item.rightBarButtonItems = (node.actions ?? []).enumerated().reversed().map { index, action in
                button(action, part: "actions.\(index)")
            }
        }

        private func button(_ action: PrototypeAppBarAction, part: String) -> UIBarButtonItem {
            let model = model
            let item = UIBarButtonItem(
                title: action.label,
                image: prototypeSymbol(action.icon).flatMap { UIImage(systemName: $0) },
                primaryAction: nil
            )
            item.primaryAction = UIAction(title: action.label, image: item.image) { _ in
                model.activate(.appBarButton(action))
            }
            item.accessibilityLabel = action.label
            item.accessibilityIdentifier = node.partIdentifier(part)
            return item
        }

        func sizeThatFits(_ proposal: ProposedViewSize, uiView bar: UINavigationBar, context _: Context) -> CGSize? {
            let width = proposal.width.flatMap { $0.isFinite ? $0 : nil } ?? bar.intrinsicContentSize.width
            let own = bar.sizeThatFits(CGSize(width: width, height: 0))
            return CGSize(width: width, height: Swift.max(large ? 96 : 44, own.height))
        }
    }
#endif
