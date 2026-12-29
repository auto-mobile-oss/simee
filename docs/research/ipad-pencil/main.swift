// Logs every touch and hover it receives (../ipad-pencil.md).
import UIKit

private let log = FileManager.default.temporaryDirectory.appendingPathComponent("pen.log")

private enum Probe {
    static func record(_ line: String) {
        guard let file = try? FileHandle(forWritingTo: log) else { return }
        file.seekToEndOfFile()
        file.write(Data((line + "\n").utf8))
    }
}

final class Pad: UIView {
    private func record(_ name: String, _ touches: Set<UITouch>) {
        for t in touches {
            let p = t.location(in: nil)
            Probe.record(String(
                format: "%@ type=%d at=%.1f,%.1f force=%.3f max=%.3f altitude=%.3f azimuth=%.3f roll=%.3f",
                name, t.type.rawValue, p.x, p.y, t.force, t.maximumPossibleForce, t.altitudeAngle, t.azimuthAngle(in: nil), t.rollAngle))
        }
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) { record("began", touches) }
    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) { record("moved", touches) }
    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { record("ended", touches) }
    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { record("cancelled", touches) }

    @objc func hover(_ g: UIHoverGestureRecognizer) {
        let p = g.location(in: nil)
        Probe.record(String(
            format: "hover state=%d at=%.1f,%.1f z=%.3f altitude=%.3f azimuth=%.3f",
            g.state.rawValue, p.x, p.y, g.zOffset, g.altitudeAngle, g.azimuthAngle(in: nil)))
    }
}

@main
final class App: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication, configurationForConnecting session: UISceneSession, options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
        configuration.delegateClass = Scene.self
        return configuration
    }
}

final class Scene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let (window, controller, pad) = (UIWindow(windowScene: scene), UIViewController(), Pad())
        pad.backgroundColor = .white
        pad.isMultipleTouchEnabled = true
        pad.addGestureRecognizer(UIHoverGestureRecognizer(target: pad, action: #selector(Pad.hover(_:))))
        controller.view = pad
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
        try? Data().write(to: log)
        Probe.record("ready \(window.bounds)")
    }
}
