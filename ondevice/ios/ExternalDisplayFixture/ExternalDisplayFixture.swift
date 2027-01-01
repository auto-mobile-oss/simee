import UIKit

/// Teal on the device, orange on an external display, each naming its size in points, so a screenshot says which scene
/// it caught and at what size.
@main
final class FixtureAppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _: UIApplication,
        configurationForConnecting session: UISceneSession,
        options _: UIScene.ConnectionOptions
    )
        -> UISceneConfiguration
    {
        let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
        configuration.delegateClass = SceneDelegate.self
        return configuration
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options _: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let external = session.role == .windowExternalDisplayNonInteractive
        let size = scene.screen.bounds.size
        let label = UILabel()
        label.text = "\(external ? "External" : "Device") \(Int(size.width))x\(Int(size.height)) @\(Int(scene.screen.scale))"
        label.font = .systemFont(ofSize: external ? 48 : 24)
        label.textAlignment = .center
        label.backgroundColor = external ? .orange : .systemTeal
        label.accessibilityIdentifier = external ? "external" : "device"
        let controller = UIViewController()
        controller.view = label
        let window = UIWindow(windowScene: scene)
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
        if !external {
            Self.registerAccessory(on: controller)
        }
    }

    /// iOS 27 shows a scene on an external display only for an app that registered one as a scene accessory. By name, so
    /// the app builds with the iOS 26 SDK too: `UISceneAccessory.externalNonInteractive(sceneConfiguration:)` and
    /// `UIViewController.registerSceneAccessory(_:)`.
    private static func registerAccessory(on controller: UIViewController) {
        let make = NSSelectorFromString("externalNonInteractiveSceneAccessoryWithConfiguration:")
        let register = NSSelectorFromString("registerSceneAccessory:")
        guard let type = NSClassFromString("UISceneAccessory") as? NSObject.Type, type.responds(to: make),
              controller.responds(to: register) else { return }
        let configuration = UISceneConfiguration(name: nil, sessionRole: .windowExternalDisplayNonInteractive)
        configuration.delegateClass = SceneDelegate.self
        guard let accessory = type.perform(make, with: configuration)?.takeUnretainedValue() else { return }
        _ = controller.perform(register, with: accessory)
    }
}
