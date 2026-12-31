#if canImport(UIKit)
    import SwiftUI

    /// A `castButton` node (#4091): the AirPlay glyph, enabled while a route is offered. A press connects
    /// its player to the simulated route, or ends the session. It draws nothing when its `protocols`
    /// leave out AirPlay, the one an iOS device sends here.
    @MainActor
    struct PrototypeCastButtonView: View {
        let node: PrototypeNode
        let model: PrototypeModel

        var body: some View {
            if let cast = node.cast, cast.protocols?.contains("airplay") ?? true {
                let state = model.spec?.platformState["cast"]?.objectFields
                let status = state?["state"]?.stringValue ?? "unavailable"
                let device = state?["deviceName"]?.stringValue ?? ""
                let offered = ["notConnected", "connecting", "connected"].contains(status)
                Button {
                    (model.platformRegistry.modules["cast"] as? PrototypeCastModule)?.press(cast.player)
                    if node.onTap != nil { model.activate(.node(node)) }
                } label: {
                    Image(systemName: status == "connected" ? "airplayvideo.circle.fill" : "airplayvideo")
                        .font(.system(size: 22))
                        .frame(minWidth: 44, minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(!offered)
                .opacity(offered ? 1 : 0.38)
                .accessibilityLabel(node.contentDescription ?? "Cast")
                .accessibilityValue(
                    status == "connected" ? "Casting to \(device)"
                        : status == "connecting" ? "Connecting to \(device)"
                        : offered ? "Not connected" : "No cast devices"
                )
                .accessibilityIdentifier(node.testTag ?? node.id ?? "castButton")
            }
        }
    }
#endif
