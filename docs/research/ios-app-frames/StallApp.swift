// The janky test app behind docs/research/ios-app-frames.md (#676): the ground truth `frame_stats`
// is checked against on a simulator, where Instruments' Animation Hitches doesn't run.
//
// A square moves every display frame (a CADisplayLink sets its position with implicit actions off,
// so the app commits a Core Animation transaction each vsync). Every `-everyMs` (500) the main
// thread sleeps `-stallMs` (60), and the app logs each stall's start and end, wall clock in Unix
// microseconds, to <tmp>/stalls.log and to stdout (`STALL <start_us> <end_us>`).
//
// Launch arguments:
//   -stallMs N   each stall's length in milliseconds (default 60; 0: no stalls, a steady app)
//   -everyMs N   time between stall starts in milliseconds (default 500)
//   -stallIn layout  stall inside a view's layoutSubviews, so inside UIKit's update sequence
//                (`slow_ui_thread`), instead of in a timer between frames (the default)
import UIKit

final class Stalls {
    /// Launch arguments arrive as strings, so `-stallMs 0` is read with `integer(forKey:)`.
    static let stallMs: Int = UserDefaults.standard.object(forKey: "stallMs") == nil ? 60 : UserDefaults.standard.integer(forKey: "stallMs")
    static let everyMs: Int = {
        let n = UserDefaults.standard.integer(forKey: "everyMs")
        return n > 0 ? n : 500
    }()
    static let inLayout = UserDefaults.standard.string(forKey: "stallIn") == "layout"
    static let path = (NSTemporaryDirectory() as NSString).appendingPathComponent("stalls.log")
    private let file: FileHandle?

    init() {
        FileManager.default.createFile(atPath: Stalls.path, contents: nil)
        file = FileHandle(forWritingAtPath: Stalls.path)
    }

    static func nowUs() -> Int64 { Int64(Date().timeIntervalSince1970 * 1_000_000) }

    func stall() {
        guard Stalls.stallMs > 0 else { return }
        let start = Stalls.nowUs()
        usleep(useconds_t(Stalls.stallMs * 1000))
        let line = "STALL \(start) \(Stalls.nowUs())\n"
        print(line, terminator: "")
        file?.write(Data(line.utf8))
    }
}

/// A view whose layout stalls when asked: the stall runs inside UIKit's update sequence.
final class StallView: UIView {
    var stalls: Stalls?
    var pending = false

    override func layoutSubviews() {
        super.layoutSubviews()
        if pending {
            pending = false
            stalls?.stall()
        }
    }
}

final class Mover: NSObject {
    let layer = CALayer()
    var x: CGFloat = 0
    var link: CADisplayLink?

    func start(in view: UIView) {
        layer.backgroundColor = UIColor.systemOrange.cgColor
        layer.frame = CGRect(x: 0, y: 200, width: 80, height: 80)
        view.layer.addSublayer(layer)
        let link = CADisplayLink(target: self, selector: #selector(tick))
        link.add(to: .main, forMode: .common)
        self.link = link
    }

    @objc func tick() {
        x = (x + 4).truncatingRemainder(dividingBy: 300)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer.position = CGPoint(x: 40 + x, y: 240)
        CATransaction.commit()
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(_ application: UIApplication, configurationForConnecting session: UISceneSession, options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: nil, sessionRole: session.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
}

/// iOS 27 requires the scene lifecycle (a scene-less app traps at launch).
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    let mover = Mover()
    let stalls = Stalls()
    var timer: Timer?

    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options connectionOptions: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        let root = UIViewController()
        let view = StallView()
        view.stalls = stalls
        root.view = view
        root.view.backgroundColor = .systemBackground
        window.rootViewController = root
        window.makeKeyAndVisible()
        self.window = window
        mover.start(in: root.view)
        let every = TimeInterval(Stalls.everyMs) / 1000
        timer = Timer.scheduledTimer(withTimeInterval: every, repeats: true) { [stalls] _ in
            if Stalls.inLayout {
                view.pending = true
                view.setNeedsLayout()
            } else {
                stalls.stall()
            }
        }
        print("STALLAPP stallMs=\(Stalls.stallMs) everyMs=\(Stalls.everyMs) inLayout=\(Stalls.inLayout) log=\(Stalls.path)")
    }
}
