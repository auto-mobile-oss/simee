// The test app scripts/bench/ios-api.py's `prefs-app` suite measures `prefs_*` against (#178).
// It logs to Documents/seen.log, one line per event with the wall time in seconds:
//   <time> START
//   <time> WROTE inapp_tick <n>       its own UserDefaults write, once a second
//   <time> SEEN <key> <value>         a `bench_` key of its UserDefaults changed (polled every 10 ms)
//   <time> KVO <key> <value>          a KVO notice for one of the `bench_` keys it names up front
//   <time> DIDCHANGE                  UserDefaults.didChangeNotification
// No SDK, no network: the host reads the log from the app's data container.
import UIKit

let logURL = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0].appendingPathComponent("seen.log")
let kvoKeys = (0..<16).map { "bench_\($0)" }

func note(_ s: String) {
    let line = String(format: "%.6f ", Date().timeIntervalSince1970) + s + "\n"
    if let h = try? FileHandle(forWritingTo: logURL) {
        h.seekToEndOfFile()
        h.write(Data(line.utf8))
        h.closeFile()
    } else {
        try? Data(line.utf8).write(to: logURL)
    }
}

func describe(_ v: Any?) -> String {
    guard let v = v else { return "nil" }
    return "\(type(of: v)):\(v)".replacingOccurrences(of: "\n", with: " ")
}

func benchValues() -> [String: String] {
    var out: [String: String] = [:]
    for (k, v) in UserDefaults.standard.dictionaryRepresentation() where k.hasPrefix("bench_") {
        out[k] = describe(v)
    }
    return out
}

class Observer: NSObject {
    override func observeValue(forKeyPath keyPath: String?, of object: Any?, change: [NSKeyValueChangeKey: Any]?, context: UnsafeMutableRawPointer?) {
        let k = keyPath ?? "?"
        note("KVO \(k) \(describe(UserDefaults.standard.object(forKey: k)))")
    }
}

class AppDelegate: UIResponder, UIApplicationDelegate {
    let observer = Observer()
    var last: [String: String] = [:]
    var tick = 0

    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        note("START")
        let d = UserDefaults.standard
        for k in kvoKeys { d.addObserver(observer, forKeyPath: k, options: [.new], context: nil) }
        NotificationCenter.default.addObserver(forName: UserDefaults.didChangeNotification, object: nil, queue: .main) { _ in note("DIDCHANGE") }
        last = benchValues()
        Timer.scheduledTimer(withTimeInterval: 0.01, repeats: true) { _ in
            let now = benchValues()
            for k in Set(now.keys).union(self.last.keys) where now[k] != self.last[k] {
                note("SEEN \(k) \(now[k] ?? "nil")")
            }
            self.last = now
        }
        Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { _ in
            self.tick += 1
            d.set(self.tick, forKey: "inapp_tick")
            note("WROTE inapp_tick \(self.tick)")
        }
        return true
    }
}

// iOS 27 requires the scene lifecycle.
@objc(SceneDelegate)
class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession, options connectionOptions: UIScene.ConnectionOptions) {
        guard let ws = scene as? UIWindowScene else { return }
        window = UIWindow(windowScene: ws)
        window?.rootViewController = UIViewController()
        window?.makeKeyAndVisible()
    }
}

UIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, NSStringFromClass(AppDelegate.self))
