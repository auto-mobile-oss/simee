@testable import AutoMobilePrototypeAgentCore
import XCTest

/// The simulated peripherals (#4095) replay the fixtures the Kotlin twin and the host replay.
@MainActor
final class PrototypeBleTests: XCTestCase {
    private func fixture(_ path: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0 ..< 5 {
            root.deleteLastPathComponent()
        }
        return try Data(contentsOf: root.appendingPathComponent("test/fixtures/prototype-spec/\(path)"))
    }

    private func list(_ path: String, _ key: String) throws -> [[String: JSONValue]] {
        let file = try JSONDecoder().decode([String: JSONValue].self, from: fixture(path))
        guard case let .array(values)? = file[key] else { return [] }
        return values.compactMap(\.objectFields)
    }

    func testOneValueLimitHoldsInTheContractAndTheCodecs() {
        XCTAssertEqual(PrototypeBleEvents.limit("VALUE_BYTES"), PrototypeBleCodecs.maxValueBytes)
    }

    func testSharedEventsAreReadOrRefusedWithTheSameWords() throws {
        let cases = try list("ble/events.json", "cases")
        for test in cases {
            var refused: String?
            do { _ = try PrototypeBleEvents.read(test["event"]?.stringValue ?? "", test["data"] ?? .null) }
            catch { refused = PrototypePlatformSimulation.message(error) }
            XCTAssertEqual(refused, test["error"]?.stringValue, test["name"]?.stringValue ?? "")
        }
        XCTAssertGreaterThan(cases.count, 40)
    }

    func testSharedScriptsPlayTheSameWay() throws {
        let scripts = try list("ble/simulator.json", "scripts")
        for script in scripts {
            var simulator = PrototypeBleSimulator()
            guard case let .array(steps)? = script["steps"] else { return XCTFail("no steps") }
            for (index, step) in steps.compactMap(\.objectFields).enumerated() {
                try play(&simulator, step, "\(script["name"]?.stringValue ?? "") step \(index)")
            }
        }
        XCTAssertGreaterThan(scripts.count, 10)
    }

    private func play(_ simulator: inout PrototypeBleSimulator, _ step: [String: JSONValue], _ at: String) throws {
        if let state = step["state"] { return XCTAssertEqual(.object(simulator.state), state, at) }
        if let event = step["simulate"]?.stringValue {
            var refused: String?
            var delivered: JSONValue?
            do { delivered = try simulator.simulate(event, step["data"] ?? .null) }
            catch { refused = PrototypePlatformSimulation.message(error) }
            XCTAssertEqual(refused, step["refused"]?.stringValue, at)
            if refused == nil { XCTAssertEqual(delivered ?? .null, step["delivered"], at) }
            return
        }
        let call = try XCTUnwrap(step["call"]?.stringValue)
        let args = try XCTUnwrap(step["args"]?.objectFields)
        // Every call of a script is one the runtime would let through.
        XCTAssertNil(
            PrototypePlatformDriver.invalidArguments(PlatformCall(callId: "c", call: call, args: args)), at
        )
        let expected: PlatformCallResult
        if let error = step["error"]?.objectFields {
            expected = try .failure(
                XCTUnwrap(PlatformErrorCode(rawValue: error["code"]?.stringValue ?? "")),
                error["message"]?.stringValue ?? ""
            )
        } else { expected = try .success(XCTUnwrap(step["result"])) }
        XCTAssertEqual(simulator.call(String(call.dropFirst(4)), args), expected, at)
    }

    func testScanningHoldsUntilEveryScanEndsAndAnOldScanEndsNothingNewer() {
        var simulator = PrototypeBleSimulator()
        let first = simulator.beginScan()
        let second = simulator.beginScan()
        simulator.endScan(first)
        XCTAssertEqual(simulator.state["scanning"], .bool(true))
        simulator.clear()
        XCTAssertEqual(simulator.state["scanning"], .bool(false))
        let third = simulator.beginScan()
        simulator.endScan(second)
        XCTAssertEqual(simulator.state["scanning"], .bool(true))
        simulator.endScan(third)
        XCTAssertEqual(simulator.state["scanning"], .bool(false))
    }

    /// Records what a driver over one presentation of the corpus' heart rate spec reports.
    @MainActor
    private final class Shown {
        let driver: PrototypePlatformDriver
        var session = PrototypeSession()
        var events: [PlatformEvent] = []
        var completions: [(PlatformCallResult, Bool)] = []

        init(_ registry: PrototypePlatformRegistry, _ spec: PrototypeSpec) throws {
            driver = PrototypePlatformDriver(registry: registry.forPresentation(), clock: ManualClock())
            try session.show(spec)
            driver.onEvent = { [weak self] in self?.events.append($0) }
            driver.onComplete = { [weak self] _, result, _, simulated in
                self?.completions.append((result, simulated))
            }
        }

        func simulate(_ event: String, _ data: String) throws -> String? {
            try driver.simulate(id: "platform-ble", event: event, data: decodeJSON(data), session: session)
        }

        var ble: [String: JSONValue] { driver.registry.snapshot["ble"]?.objectFields ?? [:] }

        func call(_ actions: String) async throws {
            _ = try session.run(decodeActions(actions))
            driver.perform(session.takePlatformCommands())
            await driver.settled()
        }
    }

    private static let strap = #"""
    {"peripherals":[{"id":"hr-1","name":"Polar H10","services":[
     {"uuid":"180D","characteristics":[{"uuid":"2A37","properties":["notify"]}]}]}]}
    """#
    private static let beat = #"{"device":"hr-1","characteristic":"2A37","value":"0048"}"#
    private static let connect = #"[{"type":"platform","call":"ble.connect","args":{"device":{"value":"hr-1"}}}]"#

    func testAStrapIsFoundConnectedAndHeardInOnePresentationAlone() async throws {
        let spec = try JSONDecoder().decode(PrototypeSpec.self, from: fixture("valid/platform-ble.json"))
        let registry = PrototypePlatformRegistry(modules: [PrototypeBleModule(wait: { _ in })])
        XCTAssertTrue(registry.capabilities.contains("prototype_platform_ble_v1"))
        let shown = try Shown(registry, spec)
        let other = try Shown(registry, spec)

        try await shown.call(Self.connect)
        XCTAssertEqual(shown.completions.last?.0, .failure(.unavailable, "hardware_unavailable"))
        XCTAssertEqual(shown.completions.last?.1, false)

        XCTAssertNil(try shown.simulate("ble.adapter", Self.strap))
        XCTAssertEqual(
            shown.events, [PlatformEvent(simulating: "ble.adapter", data: .object(["state": .string("on")]))]
        )
        XCTAssertEqual(shown.driver.registry.reportMode(for: "ble"), .simulated)
        XCTAssertEqual(other.ble["state"], .string("unsupported"))

        try await shown.call(#"[{"type":"platform","call":"ble.scan","args":{"namePrefix":{"value":"Polar"}}}]"#)
        guard case let .success(.array(found))? = shown.completions.last?.0 else { return XCTFail("no scan") }
        XCTAssertEqual(found.first?.objectFields?["id"], .string("hr-1"))
        XCTAssertEqual(shown.completions.last?.1, true)
        XCTAssertEqual(shown.ble["scanning"], .bool(false))

        try await shown.call(Self.connect)
        XCTAssertEqual(shown.ble["connection"], .string("connected"))
        XCTAssertNil(try shown.simulate("ble.notification", Self.beat))
        XCTAssertEqual(shown.events.count, 1, "nothing subscribed yet")
        try await shown.call(#"""
        [{"type":"platform","call":"ble.subscribe","args":{"device":{"value":"hr-1"},"service":{"value":"180D"},
          "characteristic":{"value":"2A37"},"decode":{"value":"gatt.heart_rate_measurement"}}}]
        """#)
        XCTAssertNil(try shown.simulate("ble.notification", Self.beat))
        XCTAssertEqual(
            shown.events.last?.data.objectFields?["value"]?.objectFields?["heartRate"], .number(72)
        )

        XCTAssertEqual(
            try shown.simulate("ble.adapter", #"{"peripherals":[{"id":"x"}]}"#),
            "invalid_args: peripherals[0].name must be 1 to 29 bytes"
        )
        XCTAssertEqual(shown.ble["connection"], .string("connected"))
        shown.driver.clearOutcomes()
        XCTAssertEqual(shown.ble["state"], .string("unsupported"))
        XCTAssertEqual(shown.ble["connected"], .number(0))
    }
}
