@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Channels through the module, over transports and timers the test drives (#4060).
@MainActor
final class PrototypeRealtimeTests: XCTestCase {
    @MainActor
    private final class Transport: PrototypeChannelTransport {
        @MainActor
        final class Connection: PrototypeChannelConnection {
            var sent: [String] = []
            var closes: [Int] = []
            func send(_ text: String) -> Bool { sent.append(text); return true }
            func close(code: Int, reason _: String) { closes.append(code) }
        }

        struct Open {
            let request: PrototypeChannelOpenRequest
            let listener: PrototypeChannelListener
            let connection: Connection
        }

        var opens: [Open] = []
        /// How many of the next opens throw.
        var failures = 0

        func open(_ request: PrototypeChannelOpenRequest, listener: PrototypeChannelListener) throws
            -> any PrototypeChannelConnection
        {
            if failures > 0 { failures -= 1; throw URLError(.badURL) }
            let open = Open(request: request, listener: listener, connection: Connection())
            opens.append(open)
            return open.connection
        }
    }

    /// Fires the live timers of one delay.
    private final class Timers: PrototypeClock {
        final class Timer: PrototypeTimerHandle {
            let delay: Int
            var fire: (() -> Void)?
            init(_ delay: Int, _ fire: @escaping () -> Void) { self.delay = delay; self.fire = fire }
            func cancel() { fire = nil }
        }

        private var timers: [Timer] = []
        var pending: [Int] { timers.filter { $0.fire != nil }.map(\.delay).sorted() }

        func schedule(afterMilliseconds delay: Int, _ fire: @escaping () -> Void) -> any PrototypeTimerHandle {
            let timer = Timer(delay, fire)
            timers.append(timer)
            return timer
        }

        func fire(_ delay: Int) {
            for timer in timers where timer.delay == delay {
                let fire = timer.fire
                timer.fire = nil
                fire?()
            }
        }
    }

    /// A shown session with its channels, as the model wires them.
    @MainActor
    private final class Shown {
        var session = PrototypeSession()
        var events: [PrototypeEvent] = []
        let transport = Transport()
        let timers = Timers()
        private(set) var module: PrototypeRealtimeModule!

        init(_ spec: PrototypeSpec) throws {
            module = PrototypeRealtimeModule(
                config: .init(host: transport, device: transport, random: { 0.5 }, newID: { "c" }),
                sink: .init(
                    exclusively: { try $0() },
                    isCurrent: { [weak self] in self?.session.accepts($0) == true },
                    apply: { [weak self] effect in
                        guard let self else { return }
                        events += try session.applyChannelEffect(effect)
                    }
                ),
                clock: timers
            )
            try show(spec)
        }

        func show(_ spec: PrototypeSpec) throws {
            try session.show(spec)
            module.begin(prototypeID: spec.id)
            module.update(session.spec?.channels?.objectFields ?? [:])
            module.show()
        }

        func settle() async {
            for _ in 0 ..< 4 {
                await module.settled()
            }
        }

        func call(_ name: String, _ args: [String: JSONValue] = [:]) async -> PlatformCallResult {
            await module.call(.init(
                callId: "x", call: "realtime.\(name)", args: args.merging(["channel": .string("chat")]) { $1 }
            ))
        }

        var channel: [String: JSONValue] {
            session.spec?.platformState["realtime"]?.objectFields?["chat"]?.objectFields ?? [:]
        }

        var status: String? { channel["status"]?.stringValue }

        func named(_ event: String) -> [JSONValue] {
            events.map(\.payload).filter { $0.objectFields?["event"] == .string(event) }
        }
    }

    private func spec(_ channel: String, state: String = #"{"n":0}"#) throws -> PrototypeSpec {
        try decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"state":\(state),"requires":{"platform":["realtime"]},
         "channels":{"chat":\(channel)},"root":{"type":"text","text":"x"}}
        """)
    }

    private func add(_ step: Int) -> String { #"[{"type":"increment","key":"n","by":\#(step)}]"# }

    func testALostConnectionReconnectsAndSendsWhatWaited() async throws {
        let shown = try Shown(spec(#"{"kind":"websocket","url":"wss://e.com"}"#))
        await shown.settle()
        XCTAssertEqual(shown.status, "connecting")
        shown.transport.opens[0].listener.opened()
        await shown.settle()
        XCTAssertEqual(shown.status, "open")

        shown.transport.opens[0].listener.closed(nil, nil, .init(code: "network", message: "gone"))
        await shown.settle()
        XCTAssertEqual(shown.status, "reconnecting")
        XCTAssertEqual(shown.channel["error"]?.objectFields?["code"], .string("network"))
        let sent = await shown.call("send", ["body": .string("while away")])
        XCTAssertEqual(sent, .success(.object([:])))

        let delay = try XCTUnwrap(shown.timers.pending.first)
        shown.timers.fire(delay)
        await shown.settle()
        XCTAssertEqual(shown.transport.opens.count, 2)
        shown.transport.opens[1].listener.opened()
        await shown.settle()
        XCTAssertEqual(shown.status, "open")
        XCTAssertEqual(shown.transport.opens[1].connection.sent, ["while away"])
        // The first connection has nothing more to say.
        shown.transport.opens[0].listener.frame("{}", nil, nil)
        await shown.settle()
        XCTAssertEqual(shown.channel["framesIn"], .number(0))
    }

    func testAReconnectThatCannotOpenIsTriedAgain() async throws {
        let shown = try Shown(spec(#"{"kind":"websocket","url":"wss://e.com"}"#))
        await shown.settle()
        shown.transport.failures = 1
        shown.transport.opens[0].listener.closed(1006, nil, nil)
        await shown.settle()
        let first = try XCTUnwrap(shown.timers.pending.first)
        shown.timers.fire(first)
        await shown.settle()
        XCTAssertEqual(shown.transport.opens.count, 1, "that open threw")
        XCTAssertEqual(shown.status, "reconnecting")
        let second = try XCTUnwrap(shown.timers.pending.first)
        XCTAssertGreaterThan(second, first, "backing off")
        shown.timers.fire(second)
        await shown.settle()
        XCTAssertEqual(shown.transport.opens.count, 2)
    }

    func testAnEventStreamResumesAfterTheServersLastId() async throws {
        let shown = try Shown(spec(#"{"kind":"sse","url":"https://e.com"}"#))
        await shown.settle()
        shown.transport.opens[0].listener.opened()
        shown.transport.opens[0].listener.frame("{}", "tick", "41")
        await shown.settle()
        XCTAssertTrue(shown.module.simulate(.init(
            event: "realtime.frame", data: .object(["channel": .string("chat"), "data": .null, "id": .string("99")])
        )))
        shown.transport.opens[0].listener.closed(nil, nil, nil)
        await shown.settle()
        // The shorter one shows the frames that came.
        try shown.timers.fire(XCTUnwrap(shown.timers.pending.last))
        await shown.settle()
        XCTAssertEqual(shown.transport.opens.map(\.request.lastEventID), [nil, "41"], "a simulated id is not the server's")
    }

    /// The host sends only what the agent advertises.
    func testRealtimeAdvertisesThatItsFramesCanBeSimulated() {
        let registry = PrototypePlatformRegistry(modules: [])
        XCTAssertFalse(registry.capabilities.contains("simulate_prototype_platform"))
        XCTAssertTrue(registry.realtimeCapabilities().contains("simulate_prototype_platform"))
        let media = PrototypePlatformRegistry(modules: [PrototypeTestPlatformModule()])
        let all = media.capabilities + media.realtimeCapabilities()
        XCTAssertEqual(all.filter { $0 == "simulate_prototype_platform" }.count, 1)
    }

    func testASimulatedFrameIsRoutedLikeAServersWithoutAConnection() async throws {
        let shown = try Shown(spec("""
        {"kind":"websocket","url":"wss://e.com","connect":"manual",
         "routes":[{"when":{"pointer":"/type","equals":"message"},"actions":\(add(1))}]}
        """))
        await shown.settle()
        let driver = PrototypePlatformDriver(registry: PrototypePlatformRegistry(modules: []), clock: shown.timers)
        driver.realtime = shown.module
        func simulate(_ event: String, _ data: String) throws -> String? {
            try driver.simulate(id: "p", event: event, data: decodeJSON(data), session: shown.session)
        }
        XCTAssertNil(try simulate("realtime.frame", #"{"channel":"chat","data":{"type":"message"},"event":"m"}"#))
        XCTAssertNil(try simulate("realtime.frame", #"{"channel":"chat","data":"not json"}"#))
        await shown.settle()
        shown.timers.fire(PrototypeChannelLimits.flushMs)
        await shown.settle()

        XCTAssertTrue(shown.transport.opens.isEmpty)
        XCTAssertEqual(shown.session.state["n"], .number(1))
        XCTAssertEqual(shown.channel["framesIn"], .number(1))
        XCTAssertEqual(shown.channel["framesDropped"], .number(1))
        XCTAssertEqual(shown.status, "idle")
        let frames = shown.named("realtime.frame").compactMap(\.objectFields)
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames.first?["simulated"], .bool(true))
        XCTAssertEqual(
            frames.first?["data"], try decodeJSON(#"{"channel":"chat","data":{"type":"message"},"event":"m"}"#)
        )

        for (event, data) in [
            ("realtime.status", #"{"channel":"chat","status":"open"}"#),
            ("realtime.frame", #"{"channel":"other","data":1}"#), ("realtime.frame", #"{"channel":"chat"}"#),
        ] {
            XCTAssertEqual(try simulate(event, data)?.hasPrefix("unsupported: only realtime.frame"), true, data)
        }
    }

    func testAFrameForTheOldRoutesDoesNotRunOnTheNewSpec() async throws {
        func routed(_ step: Int) throws -> PrototypeSpec {
            try spec(#"{"kind":"websocket","url":"wss://e.com","routes":[{"actions":\#(add(step))}]}"#)
        }
        let shown = try Shown(routed(1))
        await shown.settle()
        shown.transport.opens[0].listener.opened()
        shown.transport.opens[0].listener.frame("{}", nil, nil)
        await shown.settle()
        // The frame waits for the flush while the same prototype is shown with another route.
        shown.timers.fire(PrototypeChannelLimits.flushMs)
        try shown.show(routed(10))
        await shown.settle()
        XCTAssertEqual(shown.session.state["n"], .number(0))
        XCTAssertEqual(shown.transport.opens.count, 2, "the changed channel connects anew")
        shown.transport.opens[1].listener.opened()
        shown.transport.opens[1].listener.frame("{}", nil, nil)
        await shown.settle()
        shown.timers.fire(PrototypeChannelLimits.flushMs)
        await shown.settle()
        XCTAssertEqual(shown.session.state["n"], .number(10))
    }

    func testDisconnectEndsAChannelAndConnectStartsItAgain() async throws {
        let shown = try Shown(spec(#"{"kind":"websocket","url":"wss://e.com"}"#))
        await shown.settle()
        shown.transport.opens[0].listener.opened()
        await shown.settle()
        let disconnected = await shown.call("disconnect")
        XCTAssertEqual(disconnected, .success(.object([:])))
        XCTAssertEqual(shown.status, "closed")
        XCTAssertEqual(shown.transport.opens[0].connection.closes, [1000])
        let refused = await shown.call("send", ["body": .string("x")])
        XCTAssertEqual(refused, .failure(.platformError, "Channel is not connected"))
        let connected = await shown.call("connect")
        XCTAssertEqual(connected, .success(.object([:])))
        XCTAssertEqual(shown.transport.opens.count, 2)
        let long = await shown.call("send", ["body": .string(String(repeating: "x", count: 16385))])
        XCTAssertEqual(long, .failure(.platformError, "A send is limited to 16384 bytes"))
    }

    func testTheRuntimeReportsItsChannels() throws {
        let shown = try Shown(spec(#"{"kind":"sse","url":"https://e.com"}"#))
        let registry = PrototypePlatformRegistry(modules: [])
        XCTAssertNil(registry.report(runtime: .iosAgent, inFlight: [:]).modules["realtime"])
        let module = registry.report(runtime: .iosAgent, inFlight: [:], realtime: shown.module).modules["realtime"]
        XCTAssertEqual(module?.availability, .ready)
        XCTAssertEqual(module?.mode, .real)
    }
}
