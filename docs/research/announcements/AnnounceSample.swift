// The sample app behind docs/observe.md "UI events" (#3048): posts an accessibility announcement
// on a timer, so a `watch --events` reader can be checked against what the app said and when.
//
// Launch arguments:
//   -every N   seconds between announcements (default 2)
// Each post goes to stdout as `ANNOUNCE {"n":..,"text":..,"up_ms":..}`: `up_ms` is the uptime clock
// (CLOCK_UPTIME_RAW) at the post, the clock a `watch` event's `device_uptime_ms` reads, so the
// latency to the host is the event's `captured_ns` against the same instant on the host.
import SwiftUI
import UIKit

final class Announcer {
    static let shared = Announcer()
    private var count = 0
    private var timer: Timer?

    func start() {
        guard timer == nil else { return }
        let every = UserDefaults.standard.double(forKey: "every")
        timer = Timer.scheduledTimer(withTimeInterval: every > 0 ? every : 2, repeats: true) { [weak self] _ in
            self?.announce()
        }
    }

    private func announce() {
        count += 1
        let text = "Saved draft \(count)"
        let up = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1_000_000
        // Nothing on screen changes: the announcement is the only trace.
        UIAccessibility.post(notification: .announcement, argument: text)
        print("ANNOUNCE {\"n\":\(count),\"text\":\"\(text)\",\"up_ms\":\(up)}")
        fflush(stdout)
    }
}

@main
struct AnnounceSample: App {
    var body: some Scene {
        WindowGroup {
            Text("Announcing").font(.title).onAppear { Announcer.shared.start() }
        }
    }
}
