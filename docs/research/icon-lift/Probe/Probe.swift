// The touch probe (#1841): one full-screen window that records every touch it is sent, so the
// same gesture from XCUITest and from simee can be compared at the level an app (and SpringBoard)
// sees it. Each touch event becomes one line in Documents/touches.log:
//
//   <uptime s> <phase> x=<pt> y=<pt> force=<f> max=<f> radius=<pt> tol=<pt> type=<n> taps=<n>
//
// and the first event of each phase also logs the IOHIDEvent it came from (every digitizer
// field: pressure, radius, mask, sender, the finger child), as CoreFoundation describes it.
// The log is truncated when the app starts.

import UIKit

final class ProbeWindow: UIWindow {
    private var described: Set<String> = []
    private var lines: [String] = []

    static let logURL: URL = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("touches.log")

    override func sendEvent(_ event: UIEvent) {
        if event.type == .touches, let touches = event.allTouches {
            for t in touches {
                let p = t.location(in: self)
                let phase = Self.name(t.phase)
                lines.append(String(
                    format: "%.6f %@ x=%.2f y=%.2f force=%.4f max=%.4f radius=%.3f tol=%.3f type=%d taps=%d",
                    t.timestamp, phase, p.x, p.y, t.force, t.maximumPossibleForce, t.majorRadius,
                    t.majorRadiusTolerance, t.type.rawValue, t.tapCount))
                if !described.contains(phase), let hid = Self.hidDescription(event) {
                    described.insert(phase)
                    lines.append("hid[\(phase)] " + hid.replacingOccurrences(of: "\n", with: "\n  "))
                }
                if t.phase == .ended || t.phase == .cancelled {
                    flush()
                }
            }
        }
        super.sendEvent(event)
    }

    private func flush() {
        let text = lines.joined(separator: "\n") + "\n--\n"
        lines.removeAll()
        described.removeAll()
        if let h = try? FileHandle(forWritingTo: Self.logURL) {
            h.seekToEndOfFile()
            h.write(Data(text.utf8))
            try? h.close()
        }
    }

    /// The private `-[UIEvent _hidEvent]`, described by CoreFoundation; nil when it is missing.
    private static func hidDescription(_ event: UIEvent) -> String? {
        let sel = NSSelectorFromString("_hidEvent")
        guard event.responds(to: sel), let ref = event.perform(sel) else { return nil }
        return String(describing: ref.takeUnretainedValue())
    }

    private static func name(_ phase: UITouch.Phase) -> String {
        switch phase {
        case .began: return "began"
        case .moved: return "moved"
        case .stationary: return "stationary"
        case .ended: return "ended"
        case .cancelled: return "cancelled"
        default: return "phase\(phase.rawValue)"
        }
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(_ application: UIApplication,
                     didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        FileManager.default.createFile(atPath: ProbeWindow.logURL.path, contents: Data())
        return true
    }

    func application(_ application: UIApplication, configurationForConnecting session: UISceneSession,
                     options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: nil, sessionRole: session.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = ProbeWindow(windowScene: scene)
        let root = UIViewController()
        root.view.backgroundColor = .systemTeal
        root.view.accessibilityIdentifier = "probe"
        window.rootViewController = root
        window.makeKeyAndVisible()
        self.window = window
    }
}
