#if canImport(UIKit)
    import SwiftUI

    /// The runtime's own account chooser for `auth.signIn` (#4094), in the prototype's window. It carries
    /// no provider's name, logo or button, and says that the sign-in is simulated. No spec can use its
    /// `__signInSheet` identifiers.
    @MainActor
    struct PrototypeSignInSheet: View {
        let chooser: PrototypeSignInChooser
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
                        chooser.cancel()
                    }
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 0) {
                    Text("Simulated sign-in")
                        .font(.title3.weight(.semibold))
                        .foregroundColor(colors.content)
                        .padding(.horizontal, 24)
                        .padding(.vertical, 12)
                        .accessibilityAddTraits(.isHeader)
                    ForEach(chooser.accounts, id: \.id) { account in
                        Button {
                            model.consumeDeadTap()
                            chooser.choose(account.id)
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(account.name).foregroundColor(colors.content)
                                Text(account.email).font(.subheadline).foregroundColor(colors.contentVariant)
                            }
                            .padding(.horizontal, 24)
                            .frame(maxWidth: .infinity, minHeight: 56, alignment: .leading)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("__signInSheet/account/\(account.id)")
                    }
                    Button {
                        model.consumeDeadTap()
                        chooser.cancel()
                    } label: {
                        Text("Cancel")
                            .foregroundColor(colors.primary)
                            .padding(.horizontal, 24)
                            .frame(maxWidth: .infinity, minHeight: 48, alignment: .trailing)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("__signInSheet/cancel")
                }
                .padding(.top, 12)
                .padding(.bottom, max(model.safeInsets.bottom, 12))
                .frame(maxWidth: .infinity)
                .background(colors.surface)
                // A tap between the rows must not reach the scrim.
                .contentShape(Rectangle())
                .onTapGesture { model.consumeDeadTap() }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
#endif
