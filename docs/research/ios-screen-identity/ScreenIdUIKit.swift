// A UIKit-only fixture for docs/research/ios-screen-identity.md (no SwiftUI in it): a tab bar of
// two navigation controllers, one controller class pushed twice with different data, a plain
// `UIViewController` told apart only by its restoration identifier, a page sheet, a full-screen
// modal and an alert. Launched with SCREENID_SCRIPT=1 it walks itself through them, one step every
// 1.5 s. Build: ./build.sh (beside this file).
import UIKit

final class HomeViewController: UITableViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Home"
    }
}

final class DetailViewController: UIViewController {
    let id: Int
    init(id: Int) {
        self.id = id
        super.init(nibName: nil, bundle: nil)
        title = "Detail"
    }

    required init?(coder: NSCoder) { fatalError("not from a coder") }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
    }
}

final class SettingsViewController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Settings"
        view.backgroundColor = .systemBackground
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

// iOS 27 refuses an app without the scene life cycle.
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options _: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let home = UINavigationController(rootViewController: HomeViewController(style: .plain))
        home.tabBarItem = UITabBarItem(title: "Home", image: UIImage(systemName: "house"), tag: 0)
        let settings = UINavigationController(rootViewController: SettingsViewController())
        settings.tabBarItem = UITabBarItem(title: "Settings", image: UIImage(systemName: "gear"), tag: 1)
        let tabs = UITabBarController()
        tabs.viewControllers = [home, settings]
        let window = UIWindow(windowScene: scene)
        window.rootViewController = tabs
        window.makeKeyAndVisible()
        self.window = window
        if ProcessInfo.processInfo.environment["SCREENID_SCRIPT"] == "1" { run(tabs, home) }
    }

    private func run(_ tabs: UITabBarController, _ home: UINavigationController) {
        let plain: () -> UIViewController = {
            let vc = UIViewController()
            vc.restorationIdentifier = "plain-about"
            vc.title = "About"
            vc.view.backgroundColor = .systemBackground
            return vc
        }
        let steps: [() -> Void] = [
            { home.pushViewController(DetailViewController(id: 1), animated: true) },
            { home.pushViewController(DetailViewController(id: 2), animated: true) },
            { home.pushViewController(plain(), animated: true) },
            { home.popToRootViewController(animated: true) },
            {
                let sheet = UINavigationController(rootViewController: SettingsViewController())
                sheet.modalPresentationStyle = .pageSheet
                tabs.present(sheet, animated: true)
            },
            { tabs.dismiss(animated: true) },
            {
                let cover = DetailViewController(id: 3)
                cover.modalPresentationStyle = .fullScreen
                tabs.present(cover, animated: true)
            },
            { tabs.dismiss(animated: true) },
            {
                let alert = UIAlertController(title: "Alert", message: nil, preferredStyle: .alert)
                alert.addAction(UIAlertAction(title: "OK", style: .cancel))
                tabs.present(alert, animated: true)
            },
            { tabs.dismiss(animated: true) },
            { tabs.selectedIndex = 1 },
            { tabs.selectedIndex = 0 },
        ]
        for (i, step) in steps.enumerated() {
            DispatchQueue.main.asyncAfter(deadline: .now() + 2.0 + 1.5 * Double(i), execute: step)
        }
    }
}
