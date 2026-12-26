@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Events of the shared modules that the host simulates (#4049).
@MainActor
final class PrototypeModuleSimulationTests: XCTestCase {
    private final class Battery: PrototypeDeviceStatusSource {
        private var update: (@MainActor @Sendable ([String: JSONValue]) -> Void)?
        func start(_ update: @escaping @MainActor @Sendable ([String: JSONValue]) -> Void) {
            self.update = update
            read(80)
        }

        func stop() { update = nil }
        func read(_ level: Double) { update?(["level": .number(level), "state": .string("unplugged")]) }
    }

    /// Services and permission are off: only the host can give this one a fix.
    private final class Location: PrototypeLocationSource {
        var servicesEnabled: Bool { false }
        var authorization: PrototypeLocationAuthorization { .denied }
        func makePresentationSource() -> any PrototypeLocationSource { Location() }
        func requestAuthorization() async {}
        func requestFix(accuracy _: String) async throws -> PrototypeLocationFix {
            throw PrototypeLocationSourceError.unavailable
        }

        func requestTemporaryFullAccuracy() async -> Bool { false }
        func startUpdates(
            minDistanceM _: Double, _: @escaping @MainActor @Sendable (PrototypeLocationFix) -> Void
        ) {}
        func stopUpdates() {}
    }

    /// Records what a driver over one presentation reports.
    @MainActor
    private final class Shown {
        let driver: PrototypePlatformDriver
        var session = PrototypeSession()
        var events: [PlatformEvent] = []
        var states: [[String: JSONValue]] = []
        var completions: [(PlatformCallResult, Bool)] = []

        init(_ registry: PrototypePlatformRegistry, _ modules: String) throws {
            driver = PrototypePlatformDriver(registry: registry.forPresentation(), clock: ManualClock())
            try session.show(decodeSpec("""
            {"id":"p","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":[\(modules)]},
             "root":{"type":"text","text":"x"}}
            """))
            driver.onEvent = { [weak self] in self?.events.append($0) }
            driver.onState = { [weak self] in self?.states.append($0) }
            driver.onComplete = { [weak self] _, result, _, simulated in
                self?.completions.append((result, simulated))
            }
        }

        func simulate(_ event: String, _ data: String) throws -> String? {
            try driver.simulate(id: "p", event: event, data: decodeJSON(data), session: session)
        }

        func platform(_ module: String) -> JSONValue? { driver.registry.snapshot[module] }
        func mode(_ module: String) -> PrototypePlatformReport.Mode? { driver.registry.reportMode(for: module) }

        func call(_ actions: String) async throws {
            _ = try session.run(decodeActions(actions))
            driver.perform(session.takePlatformCommands())
            await driver.settled()
        }
    }

    private struct Bundle: PrototypeBundleReader {
        func containsInfoPlistKey(_: String) -> Bool { true }
    }

    func testASimulatedBatteryHoldsInOnePresentationUntilItIsCleared() throws {
        let source = Battery()
        let registry = PrototypePlatformRegistry(
            modules: [PrototypeDeviceStatusModule.battery(source: source, clock: ManualClock())]
        )
        let shown = try Shown(registry, #""battery""#)
        let other = try Shown(registry, #""battery""#)
        let real = try decodeJSON(#"{"level":80,"state":"unplugged"}"#)
        XCTAssertEqual(shown.platform("battery"), real)

        XCTAssertNil(try shown.simulate("battery.changed", #"{"level":5}"#))
        let low = try decodeJSON(#"{"level":5,"state":"unplugged"}"#)
        XCTAssertEqual(shown.events, [PlatformEvent(simulating: "battery.changed", data: low)])
        XCTAssertEqual(shown.states.last?["battery"], low)
        XCTAssertEqual(shown.mode("battery"), .simulated)
        XCTAssertEqual(other.platform("battery"), real)
        XCTAssertEqual(other.mode("battery"), .real)

        source.read(79)
        XCTAssertEqual(shown.platform("battery"), low, "a later reading does not end it")
        XCTAssertNil(try shown.simulate("battery.changed", #"{"state":"charging"}"#))
        XCTAssertEqual(shown.platform("battery"), try decodeJSON(#"{"level":5,"state":"charging"}"#))

        XCTAssertNil(try shown.simulate("battery.changed", "{}"))
        let now = try decodeJSON(#"{"level":79,"state":"unplugged"}"#)
        XCTAssertEqual(shown.platform("battery"), now)
        XCTAssertEqual(shown.events.last?.data, now)
        XCTAssertEqual(shown.mode("battery"), .real)
    }

    func testARefusedValueChangesNothing() throws {
        let registry = PrototypePlatformRegistry(
            modules: [PrototypeDeviceStatusModule.battery(source: Battery(), clock: ManualClock())]
        )
        let shown = try Shown(registry, #""battery""#)
        for data in [#"{"level":500}"#, #"{"shade":"red"}"#] {
            let refusal = try XCTUnwrap(shown.simulate("battery.changed", data))
            XCTAssertTrue(refusal.hasPrefix("invalid_args: seed."), refusal)
        }
        XCTAssertEqual(shown.mode("battery"), .real)
        XCTAssertTrue(shown.events.isEmpty)
    }

    func testAnotherShowEndsTheSimulation() throws {
        let registry = PrototypePlatformRegistry(
            modules: [PrototypeDeviceStatusModule.battery(source: Battery(), clock: ManualClock())]
        )
        let shown = try Shown(registry, #""battery""#)
        XCTAssertNil(try shown.simulate("battery.changed", #"{"level":5}"#))
        shown.driver.clearOutcomes()
        XCTAssertEqual(shown.mode("battery"), .real)
        XCTAssertEqual(shown.platform("battery"), try decodeJSON(#"{"level":80,"state":"unplugged"}"#))
    }

    func testASimulatedLocationAnswersWithoutServicesOrPermission() async throws {
        let registry = PrototypePlatformRegistry(modules: [
            PrototypeLocationModule(source: Location(), bundle: Bundle(), clock: ManualClock()),
        ])
        let shown = try Shown(registry, #""location""#)
        let request = #"[{"type":"platform","call":"location.request"}]"#
        try await shown.call(request)
        XCTAssertEqual(shown.completions.last?.0, .failure(.unavailable, "disabled"))
        XCTAssertEqual(shown.completions.last?.1, false)

        XCTAssertNil(try shown.simulate("location.updated", #"{"latitude":48.85,"longitude":2.35,"timestampMs":7}"#))
        // The event carries no coordinates, like a real one.
        XCTAssertEqual(shown.events, try [PlatformEvent(
            simulating: "location.updated", data: decodeJSON(#"{"accuracyM":5,"approximate":false}"#)
        )])
        let fix = try decodeJSON(
            #"{"latitude":48.85,"longitude":2.35,"accuracyM":5,"timestampMs":7,"approximate":false}"#
        )
        XCTAssertEqual(shown.platform("location")?.objectFields?["current"], fix)
        XCTAssertEqual(shown.mode("location"), .simulated)
        try await shown.call(request)
        XCTAssertEqual(shown.completions.last?.0, .success(fix))
        XCTAssertEqual(shown.completions.last?.1, true)

        for data in [#"{"latitude":48.85}"#, #"{"latitude":91,"longitude":2}"#, #"{"latitude":1,"longitude":2,"lat":3}"#] {
            XCTAssertEqual(try shown.simulate("location.updated", data)?.hasPrefix("invalid_args: "), true, data)
        }
        XCTAssertNil(try shown.simulate("location.updated", "{}"))
        XCTAssertEqual(shown.events.count, 1, "going back to the device's own delivers no fix")
        XCTAssertEqual(shown.mode("location"), .real)
    }

    func testAnEventWithoutDataOnlyDelivers() throws {
        let registry = PrototypePlatformRegistry(
            modules: [PrototypeBiometricModule(source: Unused(), bundle: Bundle())]
        )
        let shown = try Shown(registry, #""biometric""#)
        XCTAssertNil(try shown.simulate("biometric.attemptFailed", "{}"))
        XCTAssertEqual(shown.events, [PlatformEvent(simulating: "biometric.attemptFailed", data: .object([:]))])
        XCTAssertEqual(
            try shown.simulate("biometric.attemptFailed", #"{"a":1}"#),
            "invalid_args: biometric.attemptFailed carries no data"
        )
    }

    private final class Unused: PrototypeBiometricSource {
        func availability(allowDeviceCredential _: Bool) -> PrototypeBiometricAvailability { .platformError }
        func evaluate(title _: String, subtitle _: String?, allowDeviceCredential _: Bool) async
            -> PrototypeBiometricOutcome { .platformError }
        func cancel() {}
    }

    func testACompletionSaysTheHostChoseItsResult() throws {
        var session = PrototypeSession()
        try session.show(decodeSpec(#"""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["clipboard"]},
         "data":{"copy":{}},"root":{"type":"text","text":"x"}}
        """#))
        _ = try session.run(decodeActions(
            #"[{"type":"platform","call":"clipboard.copy","args":{"text":{"value":"x"}},"into":"/copy"}]"#
        ))
        let id = try XCTUnwrap(session.takePlatformCommands().compactMap { command -> String? in
            if case let .start(job) = command { return job.call.callId }
            return nil
        }.first)
        let events = session.completePlatformCall(id, .success(.object([:])), durationMs: 1, simulated: true)
        let completion = try XCTUnwrap(events.first { $0.name == "prototype_platform" })
        XCTAssertEqual(completion.payload.objectFields?["simulated"], .bool(true))
    }
}
