// Step 3: one SwiftUI screen under the real UIApplicationMain.
import SwiftUI
import UIKit

final class Model: ObservableObject { static let shared = Model(); @Published var taps = 0; @Published var name = "" }

struct Screen: View {
  @ObservedObject var m = Model.shared
  var body: some View {
    VStack(spacing: 24) {
      Text(m.taps == 0 ? "Not tapped" : "Tapped \(m.taps)").font(.largeTitle)
      Button("Tap me") { m.taps += 1; say("button action, taps=\(m.taps)") }.buttonStyle(.borderedProminent)
      TextField("Your name", text: $m.name).textFieldStyle(.roundedBorder).padding(.horizontal, 40)
      if m.taps > 0 { Rectangle().fill(.green).frame(height: 60) }
    }
  }
}
@main struct HostApp: App {
  init() { say("App.init"); probeStart() }
  var body: some Scene { WindowGroup { Screen().onAppear { say("onAppear"); CATransaction.setCompletionBlock { say("first frame \(sinceProcessStart()) ms after process start") } } } }
}

private let t0 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
func say(_ s: String) {
  let start = t0; let ms = (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - start) / 1_000_000
  FileHandle.standardError.write(Data("app +\(ms)ms \(s)\n".utf8))
}
/// Milliseconds since the kernel started this process: the same clock in a simulator and outside one.
func sinceProcessStart() -> Int {
  var i = kinfo_proc(), n = MemoryLayout<kinfo_proc>.stride, mib = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
  sysctl(&mib, 4, &i, &n, nil, 0)
  var now = timeval(); gettimeofday(&now, nil); let s = i.kp_proc.p_un.__p_starttime
  return (now.tv_sec - s.tv_sec) * 1000 + Int(now.tv_usec - s.tv_usec) / 1000
}
func probeStart() {
  let nc = NotificationCenter.default
  for n in [UIApplication.didFinishLaunchingNotification, UIApplication.didBecomeActiveNotification,
            UIScene.willConnectNotification, UIScene.didActivateNotification] {
    nc.addObserver(forName: n, object: nil, queue: nil) { _ in say(n.rawValue) }
  }
}
