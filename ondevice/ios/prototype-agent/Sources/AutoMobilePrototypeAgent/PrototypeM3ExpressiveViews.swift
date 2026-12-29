#if canImport(UIKit)
    import SwiftUI

    // The Material 3 Expressive components (`prototype_m3_expressive_v1`). SwiftUI has none of them, so
    // they are drawn here, as on Android, and menus open in place. Loops and morphs stop without motion.

    private struct PrototypeOutline: Shape {
        let points: @Sendable (CGRect) -> [CGPoint]
        var closed = true

        func path(in rect: CGRect) -> Path {
            var path = Path()
            path.addLines(points(rect))
            if closed { path.closeSubpath() }
            return path
        }
    }

    /// Redraws with a value that runs from 0 to 1 every `seconds`, or once with nil without motion.
    private struct PrototypeLoop<Content: View>: View {
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        let model: PrototypeModel
        let seconds: Double
        @ViewBuilder let content: (Double?) -> Content

        var body: some View {
            let moves = PrototypeMotion(specMotion: model.spec?.motion, reduceMotion: reduceMotion).spatial
            TimelineView(.animation(paused: !moves)) { context in
                content(moves
                    ? context.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: seconds) / seconds
                    : nil)
            }
        }
    }

    /// `loadingIndicator`: a turning shape whose seven lobes swell and settle.
    @MainActor
    struct PrototypeLoadingIndicatorView: View {
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let contained = node.contained == true
            PrototypeLoop(model: model, seconds: 2.6) { loop in
                PrototypeOutline { rect in
                    PrototypeM3Expressive.lobes(
                        7, radius: min(rect.width, rect.height) / 2,
                        depth: PrototypeM3Expressive.lobeDepth(loop: loop ?? 0),
                        center: CGPoint(x: rect.midX, y: rect.midY)
                    )
                }
                .fill(contained ? colors.onTonal : colors.primary)
                .rotationEffect(.degrees(360 * (loop ?? 0)))
            }
            .frame(width: 38, height: 38)
            .frame(width: 48, height: 48)
            .background { if contained { Circle().fill(colors.tonal) } }
            .accessibilityElement()
            .accessibilityLabel(node.contentDescription ?? "")
            .accessibilityValue("In progress")
            .accessibilityAddTraits(.updatesFrequently)
        }
    }

    /// `progress` with `variant: "wavy"`: the done part is a wave, the rest a straight line.
    @MainActor
    struct PrototypeWavyProgressView: View {
        @Environment(\.prototypePalette) private var palette
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let fraction = node.stateKey.map {
                prototypeProgressFraction(model.state[$0]?.numberValue ?? 0, max: node.max)
            }
            Group {
                if fraction != nil {
                    track(colors, fraction: fraction, phase: nil)
                } else {
                    PrototypeLoop(model: model, seconds: 1.2) { track(colors, fraction: nil, phase: $0) }
                }
            }
            .frame(height: 10)
            .frame(maxWidth: .infinity)
            .accessibilityElement()
            .accessibilityValue(fraction.map { "\(Int(($0 * 100).rounded())) percent" } ?? "In progress")
            .accessibilityAddTraits(.updatesFrequently)
        }

        private func track(_ colors: ComponentColors, fraction: Double?, phase: Double?) -> some View {
            let line = StrokeStyle(lineWidth: 4, lineCap: .round, lineJoin: .round)
            let span = PrototypeM3Expressive.waveSpan(fraction: fraction, phase: phase)
            return ZStack {
                PrototypeOutline(points: { rect in
                    // The round ends reach 2 points past the line, and 4 stay free after the wave.
                    let start = span.end > 0 ? rect.width * span.end + 8 : 2
                    return start < rect.width - 2
                        ? [CGPoint(x: start, y: rect.midY), CGPoint(x: rect.width - 2, y: rect.midY)] : []
                }, closed: false)
                    .stroke(colors.tonal, style: line)
                PrototypeOutline(points: { rect in
                    let (start, end) = (rect.width * span.start + 2, rect.width * span.end - 2)
                    return end - start > 4
                        ? PrototypeM3Expressive.wave(
                            from: start, to: end, middle: rect.midY, amplitude: 3, length: 40, phase: phase ?? 0
                        ) : []
                }, closed: false)
                    .stroke(colors.primary, style: line)
            }
        }
    }

    /// `segmentedButton` with `variant: "connected"`: a row of buttons whose chosen one becomes a pill.
    @MainActor
    struct PrototypeConnectedSegmentsView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let options = node.options ?? []
            let selected = node.selectedOption(state: model.state)
            let moves = PrototypeMotion(specMotion: model.spec?.motion, reduceMotion: reduceMotion).spatial
            HStack(spacing: 2) {
                ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                    let isSelected = index == selected
                    Button { model.activate(.option(node, option)) } label: {
                        Text(option.label)
                            .font(.subheadline.weight(.medium))
                            .foregroundColor(isSelected ? colors.onPrimary : colors.onTonal)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 10)
                            .frame(maxWidth: .infinity, minHeight: 44)
                            .background(
                                isSelected ? colors.primary : colors.tonal,
                                in: UnevenRoundedRectangle(cornerRadii: corners(
                                    index: index, count: options.count, inner: isSelected ? 22 : 8
                                ))
                            )
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(option.label)
                    .accessibilityAddTraits(isSelected ? .isSelected : [])
                    .prototypeIdentifier(node.partIdentifier(option.value))
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .animation(moves ? .spring(duration: 0.35, bounce: 0.3) : nil, value: selected)
        }

        private func corners(index: Int, count: Int, inner: CGFloat) -> RectangleCornerRadii {
            let (start, end) = (index == 0 ? 22 : inner, index == count - 1 ? 22 : inner)
            return RectangleCornerRadii(topLeading: start, bottomLeading: start, bottomTrailing: end, topTrailing: end)
        }
    }

    /// `button.split`: the button itself, and beside it one that opens the entries below.
    @MainActor
    struct PrototypeSplitButtonView<Leading: View>: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        let node: PrototypeNode
        let model: PrototypeModel
        @ViewBuilder let leading: () -> Leading
        @State private var open = false

        var body: some View {
            let colors = ComponentColors(palette: palette)
            let moves = PrototypeMotion(specMotion: model.spec?.motion, reduceMotion: reduceMotion).spatial
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 2) {
                    leading()
                    Button { open.toggle() } label: {
                        PrototypeGlyph(symbol: "chevron.down")
                            .rotationEffect(.degrees(open ? 180 : 0))
                            .modifier(PrototypeFilledButtonLabel(
                                style: node.ios?.buttonStyle, variant: node.variant, color: colors.onPrimary
                            ))
                    }
                    .modifier(PrototypeNamespaceButtonStyle(
                        style: node.ios?.buttonStyle, variant: node.variant, tint: colors.primary
                    ))
                    .accessibilityLabel(open ? "Close menu" : "Open menu")
                    .prototypeIdentifier(node.partIdentifier("menu"))
                }
                if open {
                    VStack(alignment: .leading, spacing: 0) {
                        PrototypeMenuView(node: node, model: model, part: "menu.") { open = false }
                    }
                    .padding(.vertical, 8)
                    .frame(maxWidth: 280)
                    .modifier(PrototypeFloatingSurface(model: model, radius: 12, platformRadius: 24))
                    .transition(.scale(scale: 0.6, anchor: .topLeading).combined(with: .opacity))
                }
            }
            .animation(moves ? .spring(duration: 0.35, bounce: 0.2) : nil, value: open)
        }
    }

    /// `fab.menu`: the floating button opens its items above itself and shows a cross meanwhile.
    @MainActor
    struct PrototypeFabMenuView: View {
        @Environment(\.prototypePalette) private var palette
        @Environment(\.accessibilityReduceMotion) private var reduceMotion
        let node: PrototypeNode
        let model: PrototypeModel
        let style: Style?
        let label: String
        @State private var open = false

        var body: some View {
            let moves = PrototypeMotion(specMotion: model.spec?.motion, reduceMotion: reduceMotion).spatial
            VStack(alignment: .trailing, spacing: 8) {
                if open {
                    ForEach(Array((node.fabItems ?? []).enumerated()), id: \.offset) { index, item in
                        entry(item, index: index)
                            .transition(.scale(scale: 0.6, anchor: .bottomTrailing).combined(with: .opacity))
                    }
                }
                toggle
                    .accessibilityLabel(node.contentDescription ?? (node.label == nil ? node.icon ?? "" : label))
                    .prototypeIdentifier(node.partIdentifier("toggle"))
            }
            .animation(moves ? .spring(duration: 0.35, bounce: 0.2) : nil, value: open)
        }

        @ViewBuilder private var toggle: some View {
            let icon = open ? "close" : nil
            let tap = {
                open.toggle()
                if node.onTap?.isEmpty == false { model.activate(.node(node)) }
            }
            if model.spec?.theme?.drawsPlatformInputs == true {
                PrototypePlatformFabView(node: node, model: model, style: style, label: label, icon: icon, tap: tap)
            } else {
                PrototypeFabView(node: node, model: model, style: style, label: label, icon: icon, tap: tap)
            }
        }

        private func entry(_ item: PrototypeAppBarAction, index: Int) -> some View {
            let colors = ComponentColors(palette: palette)
            return Button {
                open = false
                model.activate(.appBarButton(item))
            } label: {
                HStack(spacing: 12) {
                    if let symbol = prototypeSymbol(item.icon) { PrototypeGlyph(symbol: symbol) }
                    Text(item.label).font(.body.weight(.medium))
                }
                .foregroundColor(colors.onTonal)
                .padding(.horizontal, 20)
                .frame(minHeight: 52)
                .background(colors.tonal, in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(item.label)
            .prototypeIdentifier(node.partIdentifier("items.\(index)"))
        }
    }
#endif
