#if canImport(UIKit)
    import SwiftUI

    /// The runtime's own sheet for `commerce.purchase` (#4094), in the prototype's window. It carries no
    /// store's name, logo or layout and asks for no payment details, and says that nothing is charged. No
    /// spec can use its `__purchaseSheet` identifiers.
    @MainActor
    struct PrototypePurchaseSheet: View {
        let offer: PrototypePurchaseOffer
        let model: PrototypeModel
        @Environment(\.prototypePalette) private var palette
        private var colors: ComponentColors { ComponentColors(palette: palette) }

        var body: some View {
            ZStack(alignment: .bottom) {
                // Cancel is the accessible way out; the scrim would only repeat it.
                colors.scrim
                    .contentShape(Rectangle())
                    .onTapGesture {
                        model.consumeDeadTap()
                        offer.cancel()
                    }
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 8) {
                    Text("Simulated purchase")
                        .font(.title3.weight(.semibold))
                        .foregroundColor(colors.content)
                        .accessibilityAddTraits(.isHeader)
                    Text("No real charge")
                        .foregroundColor(colors.content)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .overlay(RoundedRectangle(cornerRadius: 8).stroke(colors.contentVariant))
                    Text(offer.item.title).foregroundColor(colors.content)
                    Text(offer.item.terms).font(.subheadline).foregroundColor(colors.contentVariant)
                    HStack(spacing: 8) {
                        Spacer()
                        button("Cancel", "cancel") { offer.cancel() }
                        button("Confirm", "confirm") { offer.confirm() }
                    }
                }
                .padding(.horizontal, 24)
                .padding(.top, 12)
                .padding(.bottom, max(model.safeInsets.bottom, 12))
                .frame(maxWidth: .infinity)
                .background(colors.surface)
                // A tap beside the buttons must not reach the scrim.
                .contentShape(Rectangle())
                .onTapGesture { model.consumeDeadTap() }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }

        private func button(_ label: String, _ id: String, action: @escaping () -> Void) -> some View {
            Button {
                model.consumeDeadTap()
                action()
            } label: {
                Text(label)
                    .foregroundColor(colors.primary)
                    .padding(.horizontal, 12)
                    .frame(minHeight: 48)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("__purchaseSheet/\(id)")
        }
    }
#endif
