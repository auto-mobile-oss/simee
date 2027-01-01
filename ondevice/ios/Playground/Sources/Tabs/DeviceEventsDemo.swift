import AutoMobileSDK
import LocalAuthentication
import Observation
import SwiftUI
import UIKit

/// The URLs this app was opened with (`automobile://playground/...`). The path
/// `/demos/device_events` opens `DeviceEventsDemo`, `/demos/notifications` `NotificationsDemo`, and
/// `/demos/fold?mode=...` `FoldDemo` over the whole app.
@MainActor
@Observable
final class OpenedLinks {
    static let shared = OpenedLinks()
    static let deviceEventsPath = "/demos/device_events"
    static let notificationsPath = "/demos/notifications"
    static let foldPath = "/demos/fold"
    static let motionPath = "/demos/motion"

    private(set) var last: URL?
    private(set) var count = 0
    private(set) var motion: MotionDemo.Mode?
    var showDeviceEvents = false
    var showNotifications = false
    private(set) var fold: FoldDemo.Mode?

    func open(_ url: URL) {
        last = url
        count += 1
        if url.path == Self.deviceEventsPath {
            showDeviceEvents = true
        }
        if url.path == Self.notificationsPath {
            showNotifications = true
        }
        if url.path == Self.foldPath {
            let mode = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "mode" }
            fold = mode?.value.flatMap(FoldDemo.Mode.init) ?? .good
            motion = nil
        }
        if url.path == Self.motionPath {
            let mode = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "mode" }
            motion = mode?.value.flatMap(MotionDemo.Mode.init) ?? .good
            fold = nil
        }
    }
}

// MARK: - Device Events Demo

/// Shows what the app receives from the device: a Face ID or Touch ID answer, shakes and opened
/// URLs. Each value has its own accessibility identifier.
struct DeviceEventsDemo: View {
    @State private var biometricResult = "not asked"
    @State private var shakes = 0
    @Environment(\.autoMobileTheme) private var theme

    var body: some View {
        List {
            Section("Biometrics") {
                Button("Authenticate") { authenticate() }
                    .accessibilityIdentifier("device_events_authenticate")
                value(biometricResult, id: "device_events_biometric_result")
            }

            Section("Shake") {
                value("Shakes: \(shakes)", id: "device_events_shakes")
            }

            Section("Opened URLs") {
                value("Opened: \(OpenedLinks.shared.count)", id: "device_events_url_count")
                value(OpenedLinks.shared.last?.absoluteString ?? "none", id: "device_events_last_url")
            }
        }
        .scrollContentBackground(.hidden)
        .background(theme.background)
        .background(ShakeReader { shakes += 1 })
        .playgroundContent()
        .navigationTitle("Device Events")
        .navigationBarTitleDisplayMode(.inline)
        .trackNavigation(destination: "DeviceEventsDemo")
    }

    private func value(_ text: String, id: String) -> some View {
        Text(text)
            .foregroundStyle(theme.textPrimary)
            .accessibilityIdentifier(id)
    }

    /// Biometrics only, with no passcode fallback, so the answer is the sensor's.
    private func authenticate() {
        let context = LAContext()
        context.localizedFallbackTitle = ""
        var error: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error) else {
            biometricResult = "unavailable: \(Self.name(error))"
            return
        }
        biometricResult = "waiting"
        Task { @MainActor in
            do {
                let accepted = try await context.evaluatePolicy(
                    .deviceOwnerAuthenticationWithBiometrics,
                    localizedReason: "Shows the sensor's answer"
                )
                biometricResult = accepted ? "accepted" : "refused"
            } catch {
                biometricResult = "failed: \(Self.name(error as NSError))"
            }
        }
    }

    private static func name(_ error: NSError?) -> String {
        switch error.flatMap({ LAError.Code(rawValue: $0.code) }) {
        case .biometryNotEnrolled: "not enrolled"
        case .biometryNotAvailable: "not available"
        case .biometryLockout: "locked out"
        case .authenticationFailed: "not recognized"
        case .userCancel: "canceled by the user"
        case .systemCancel, .appCancel: "canceled"
        default: "error \(error?.code ?? 0)"
        }
    }
}

/// Counts shakes while its screen shows: UIKit sends them to the first responder.
private struct ShakeReader: UIViewControllerRepresentable {
    let onShake: () -> Void

    func makeUIViewController(context _: Context) -> Controller {
        Controller()
    }

    func updateUIViewController(_ controller: Controller, context _: Context) {
        controller.onShake = onShake
    }

    final class Controller: UIViewController {
        var onShake: () -> Void = {}

        override var canBecomeFirstResponder: Bool { true }

        override func viewDidAppear(_ animated: Bool) {
            super.viewDidAppear(animated)
            becomeFirstResponder()
        }

        override func motionEnded(_ motion: UIEvent.EventSubtype, with event: UIEvent?) {
            if motion == .motionShake {
                onShake()
            } else {
                super.motionEnded(motion, with: event)
            }
        }
    }
}

#Preview {
    NavigationStack {
        DeviceEventsDemo()
    }
    .autoMobileTheme()
}
