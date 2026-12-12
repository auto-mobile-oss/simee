// The sample app behind docs/research/universal-links.md: it claims `applinks:example.test` and
// records every URL it receives, so a check can tell whether a link reached the app and how.
//
// Each delivery is written to <tmp>/links.json (an array, newest last) and to stdout as
// `LINK {"via": ..., "url": ...}`: `via` is `continue` for a universal link
// (`NSUserActivityTypeBrowsingWeb` in `scene(_:continue:)` or in the connection options at a cold
// launch) and `open` for a URL handed to `scene(_:openURLContexts:)`.
import UIKit

enum Log {
    static func record(_ via: String, _ url: URL?) {
        let entry: [String: String] = ["via": via, "url": url?.absoluteString ?? ""]
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("links.json")
        var all = (try? JSONSerialization.jsonObject(with: Data(contentsOf: file))) as? [[String: String]] ?? []
        all.append(entry)
        if let data = try? JSONSerialization.data(withJSONObject: all, options: [.sortedKeys]) {
            try? data.write(to: file)
        }
        if let line = try? JSONSerialization.data(withJSONObject: entry, options: [.sortedKeys]) {
            print("LINK \(String(decoding: line, as: UTF8.self))")
        }
        Label.shared.text = "\(via): \(url?.absoluteString ?? "")"
    }
}

enum Label {
    static let shared: UILabel = {
        let l = UILabel()
        l.numberOfLines = 0
        l.textAlignment = .center
        l.text = "waiting for a link"
        l.accessibilityIdentifier = "last-link"
        return l
    }()
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let vc = UIViewController()
        vc.view.backgroundColor = .systemBackground
        let label = Label.shared
        label.translatesAutoresizingMaskIntoConstraints = false
        vc.view.addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: vc.view.centerXAnchor),
            label.centerYAnchor.constraint(equalTo: vc.view.centerYAnchor),
            label.widthAnchor.constraint(equalTo: vc.view.widthAnchor, multiplier: 0.9),
        ])
        let window = UIWindow(windowScene: scene)
        window.rootViewController = vc
        window.makeKeyAndVisible()
        self.window = window
        for activity in options.userActivities where activity.activityType == NSUserActivityTypeBrowsingWeb {
            Log.record("continue", activity.webpageURL)
        }
        for ctx in options.urlContexts {
            Log.record("open", ctx.url)
        }
    }

    func scene(_: UIScene, continue activity: NSUserActivity) {
        guard activity.activityType == NSUserActivityTypeBrowsingWeb else { return }
        Log.record("continue", activity.webpageURL)
    }

    func scene(_: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) {
        for ctx in contexts {
            Log.record("open", ctx.url)
        }
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(_: UIApplication, configurationForConnecting session: UISceneSession, options _: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: nil, sessionRole: session.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
}
