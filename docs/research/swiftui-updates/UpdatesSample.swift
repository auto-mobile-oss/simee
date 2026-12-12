// The sample app behind docs/research/swiftui-updates.md: a counter, a List and two animations,
// with views that should and shouldn't re-evaluate. Every view's body counts itself (`Probe`), so
// a capture can be checked against the app's own numbers.
//
// Launch arguments:
//   -autodrive 1     drive itself: the counter ticks 4 times a second and the list scrolls
//   -printChanges 1  call Self._printChanges() in each body (debug reference; stdout)
//   -rows N          the list has N rows (default 500)
// The counts go to <tmp>/probe.json and to stdout (`PROBE {...}`) once a second: cumulative, with a
// wall-clock stamp and the uptime clock AttributeGraph's trace uses.
import Combine
import Observation
import SwiftUI

final class Probe: @unchecked Sendable {
    static let shared = Probe()
    private let lock = NSLock()
    private var counts: [String: Int] = [:]
    static let printChanges = UserDefaults.standard.bool(forKey: "printChanges")
    static let autodrive = UserDefaults.standard.bool(forKey: "autodrive")
    /// `-rows N`: how many rows the list has (500 unless given).
    static let rows: Int = {
        let n = UserDefaults.standard.integer(forKey: "rows")
        return n > 0 ? n : 500
    }()

    func hit(_ name: String) {
        lock.lock()
        counts[name, default: 0] += 1
        lock.unlock()
    }

    func write() {
        lock.lock()
        let snapshot = counts
        lock.unlock()
        // `up_s` is the clock AttributeGraph stamps its trace events with (CLOCK_UPTIME_RAW).
        let up = Double(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)) / 1e9
        let body: [String: Any] = ["t_ms": Int(Date().timeIntervalSince1970 * 1000), "up_s": up, "counts": snapshot]
        guard let data = try? JSONSerialization.data(withJSONObject: body, options: [.sortedKeys]) else { return }
        let url = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("probe.json")
        try? data.write(to: url, options: .atomic)
        if let line = String(data: data, encoding: .utf8) {
            print("PROBE \(line)")
            fflush(stdout)
        }
    }
}

final class Model: ObservableObject {
    @Published var published = 0
}

@Observable final class Observed {
    var value = 0
    var unread = 0
}

/// No inputs: its body should run once.
struct StaticHeader: View {
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("StaticHeader")
        Text("UI updates sample").font(.headline)
    }
}

/// Reads the counter: one body per tick.
struct CounterLabel: View {
    let count: Int
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("CounterLabel")
        Text("count \(count)").monospacedDigit()
    }
}

/// Its input changes every 8th tick: one body per 8 ticks.
struct EighthLabel: View {
    let eighth: Int
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("EighthLabel")
        Text("eighth \(eighth)")
    }
}

/// Reads an ObservableObject: one body per publish (every 2nd tick).
struct PublishedLabel: View {
    @ObservedObject var model: Model
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("PublishedLabel")
        Text("published \(model.published)")
    }
}

/// Reads one property of an @Observable; the other property changes every tick and must not
/// re-evaluate it. `value` changes every 4th tick.
struct ObservedLabel: View {
    let observed: Observed
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("ObservedLabel")
        Text("observed \(observed.value)")
    }
}

/// A repeat-forever rotation: the animation runs without re-evaluating the body.
struct Spinner: View {
    @State private var on = false
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("Spinner")
        Image(systemName: "arrow.triangle.2.circlepath")
            .rotationEffect(.degrees(on ? 360 : 0))
            .animation(.linear(duration: 1).repeatForever(autoreverses: false), value: on)
            .onAppear { on = true }
    }
}

/// The content of a TimelineView(.animation): a body every frame.
struct PulseDot: View {
    let date: Date
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("PulseDot")
        let phase = date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 1)
        Circle().frame(width: 12, height: 12).opacity(0.3 + 0.7 * phase)
    }
}

struct Row: View {
    let index: Int
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("Row")
        HStack {
            Text("Row \(index)")
            Spacer()
            Image(systemName: index % 2 == 0 ? "circle" : "square")
        }
    }
}

/// The list does not read the counter: ticks must not re-evaluate it; scrolling makes new rows.
struct Rows: View {
    let target: Int
    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("Rows")
        ScrollViewReader { proxy in
            List(0..<Probe.rows, id: \.self) { index in
                Row(index: index).id(index)
            }
            .onChange(of: target) { _, new in
                withAnimation { proxy.scrollTo(new, anchor: .top) }
            }
        }
    }
}

struct RootView: View {
    @State private var tick = 0
    @State private var target = 0
    @StateObject private var model = Model()
    @State private var observed = Observed()
    private let timer = Timer.publish(every: 0.25, on: .main, in: .common).autoconnect()

    var body: some View {
        if Probe.printChanges { let _ = Self._printChanges() }
        let _ = Probe.shared.hit("RootView")
        VStack(spacing: 8) {
            StaticHeader()
            HStack {
                CounterLabel(count: tick)
                EighthLabel(eighth: tick / 8)
                Spinner()
                TimelineView(.animation) { context in PulseDot(date: context.date) }
            }
            HStack {
                PublishedLabel(model: model)
                ObservedLabel(observed: observed)
            }
            Button("Increment") { step() }
                .accessibilityIdentifier("increment")
            Rows(target: target)
        }
        .onReceive(timer) { _ in
            if Probe.autodrive { step() }
            if tick % 4 == 0 { Probe.shared.write() }
        }
    }

    private func step() {
        tick += 1
        observed.unread += 1
        if tick % 2 == 0 { model.published += 1 }
        if tick % 4 == 0 { observed.value += 1 }
        if tick % 4 == 0 { target = (tick / 4 * 7) % max(Probe.rows - 20, 1) }
    }
}

@main
struct UpdatesSampleApp: App {
    var body: some Scene {
        WindowGroup { RootView() }
    }
}
