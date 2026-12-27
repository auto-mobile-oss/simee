import Foundation

/// The `ble` module (#4095). It has no radio: every call answers `unavailable` (`hardware_unavailable`)
/// until a host describes peripherals with a simulated `ble.adapter`, and from then on
/// `PrototypeBleSimulator` answers, permission or not. Each presentation has peripherals, links and
/// subscriptions of its own, and they go with the show.
@MainActor
final class PrototypeBleModule: PrototypeSimulatedModule {
    nonisolated static let defaultScanMs = 2000

    let name = "ble"
    let capability = "prototype_platform_ble_v1"
    let supportsSimulation = true

    private var simulator = PrototypeBleSimulator()
    /// What the event being simulated delivers: the runtime asks right after `simulate`.
    private var carried: JSONValue?
    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0
    private let wait: @Sendable (Int) async -> Void

    init(wait: @escaping @Sendable (Int) async -> Void = {
        // Cancelled, it returns at once and the scan ends.
        try? await Task.sleep(nanoseconds: UInt64($0) * 1_000_000)
    }) {
        self.wait = wait
    }

    func forPresentation() -> PrototypeBleModule { PrototypeBleModule(wait: wait) }

    var simulating: Bool { simulator.simulating }
    var state: [String: JSONValue] { simulator.state }
    func availability() -> PlatformAvailability {
        simulating ? .ready : .unavailable(PrototypePlatformReport.Reason.hardwareUnavailable.rawValue)
    }

    /// Only says when a scan starts: the host makes the events, and the runtime delivers those itself.
    var events: AsyncStream<PlatformEvent> {
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(8)
        )
        let id = nextSubscriber
        nextSubscriber += 1
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.subscribers[id] = nil }
        }
        return stream
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        let member = String(call.call.dropFirst(name.count + 1))
        let result = simulator.call(member, call.args)
        guard member == "scan", case .success = result else { return result }
        let scan = simulator.beginScan()
        refresh()
        await wait(call.args["durationMs"]?.numberValue.map { Int($0) } ?? Self.defaultScanMs)
        simulator.endScan(scan)
        refresh()
        // The host may have changed the peripherals, or turned the adapter off, meanwhile.
        return simulator.call(member, call.args)
    }

    func refusal(_ event: PlatformEvent) -> String? {
        var trial = simulator
        do { _ = try trial.simulate(event.event, event.data) }
        catch { return PrototypePlatformSimulation.message(error) }
        return nil
    }

    func simulate(_ event: PlatformEvent) -> Bool {
        do { carried = try simulator.simulate(event.event, event.data) }
        catch { return false }
        return true
    }

    func delivered(_: PlatformEvent) -> JSONValue? { carried }

    func clearSimulation() {
        simulator.clear()
        carried = nil
    }

    func stop() {
        clearSimulation()
        subscribers.values.forEach { $0.finish() }
        subscribers = [:]
    }

    private func refresh() { subscribers.values.forEach { $0.yield(.stateRefresh(name)) } }
}

extension PrototypeBleModule: PrototypePlatformReportModeSource {
    var platformReportMode: PrototypePlatformReport.Mode? { simulating ? .simulated : .real }
}
