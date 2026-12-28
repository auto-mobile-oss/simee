@testable import AutoMobilePrototypeAgentCore
import Foundation
import XCTest

/// Voice notes (#4055) with a microphone that records on paper.
@MainActor
final class PrototypeAudioRecorderTests: XCTestCase {
    private final class FakeRecorder: PrototypeVoiceRecorder {
        var allowed = true
        var refuses = false
        var heard = true
        var loudness = 0.5
        var open = false
        var starts = 0
        var ended: (@MainActor (Bool) -> Void)?
        /// What happens while the prompt is up.
        var prompt: @MainActor () -> Void = {}
        private var file: URL?

        func authorize() async -> Bool {
            prompt()
            return allowed
        }

        func start(_ file: URL, ended: @escaping @MainActor (Bool) -> Void) throws {
            if refuses { throw CocoaError(.featureUnsupported) }
            self.file = file
            self.ended = ended
            try Data([1]).write(to: file)
            open = true
            starts += 1
        }

        func level() -> Double { loudness }

        func finish() -> Bool {
            if heard, let file { try? Data([1, 2, 3]).write(to: file) }
            return heard
        }

        func close() { open = false }
    }

    private var directory = URL(fileURLWithPath: "/")
    private var recorder = FakeRecorder()
    private var clock = Clock()

    override func setUp() async throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("simee-voice-\(UUID().uuidString)")
        recorder = FakeRecorder()
        clock = Clock()
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: directory) }

    private func media(_ limits: PrototypeDeviceMediaLimits = .init()) -> PrototypeDeviceMedia {
        PrototypeDeviceMedia(directory: directory.appendingPathComponent("items"), limits: limits)
    }

    /// Each reading of the level takes as long as it asks for, and at most `readings` are taken.
    private func module(_ media: PrototypeDeviceMedia, readings: Int = 0) -> PrototypeAudioRecorderModule {
        let left = Readings(readings)
        return PrototypeAudioRecorderModule(
            recorder: recorder, media: media, directory: directory.appendingPathComponent("notes"),
            nowMs: { [clock] in clock.now },
            wait: { [clock] ms in
                if await left.take() { await clock.pass(ms) }
                else { try? await Task.sleep(for: .seconds(60)) }
            }
        )
    }

    @MainActor
    private final class Clock {
        private(set) var now = 0
        func pass(_ ms: Int) { now += ms }
    }

    private actor Readings {
        private var left: Int
        init(_ left: Int) { self.left = left }
        func take() -> Bool {
            left -= 1
            return left >= 0
        }
    }

    private func recordings() -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: directory.appendingPathComponent("notes").path)) ?? []
    }

    private func call(_ module: PrototypeAudioRecorderModule, _ name: String, _ args: [String: JSONValue] = [:]) async
        -> PlatformCallResult
    {
        await module.call(PlatformCall(callId: "1", call: "audioRecorder.\(name)", args: args))
    }

    private func status(_ module: PrototypeAudioRecorderModule) -> String? { module.state["status"]?.stringValue }

    private func code(_ result: PlatformCallResult) -> PlatformErrorCode? {
        if case let .failure(code, _) = result { code } else { nil }
    }

    /// Lets the meter run until `done`, for at most two seconds.
    private func until(_ done: () -> Bool) async throws {
        for _ in 0 ..< 200 where !done() { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(done())
    }

    private func assertNothingLeft(_ media: PrototypeDeviceMedia, line: UInt = #line) {
        XCTAssertFalse(recorder.open, line: line)
        XCTAssertEqual(recordings(), [], line: line)
        XCTAssertEqual(media.items, [], line: line)
    }

    func testAVoiceNoteIsMeteredThenBecomesAnAudioItem() async throws {
        let media = media()
        let module = module(media, readings: 3)
        XCTAssertEqual(status(module), "stopped")
        let started = await call(module, "start")
        XCTAssertEqual(started, .success(.object([:])))
        XCTAssertEqual(status(module), "recording")
        XCTAssertTrue(recorder.open)
        try await until { module.state["elapsedMs"] == .number(300) }
        XCTAssertEqual(module.state["level"], .number(0.5))
        let stopped = await call(module, "stop")
        let item = try XCTUnwrap(media.items.first)
        XCTAssertEqual(stopped, .success(item.json))
        XCTAssertEqual([item.kind, item.mimeType, item.source.rawValue], ["audio", "audio/mp4", "microphone"])
        XCTAssertEqual(item.facts.durationMs, 300)
        XCTAssertEqual(item.json.objectFields?["source"], .string("microphone"))
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(media.file(item.id))), Data([1, 2, 3]))
        XCTAssertFalse(recorder.open)
        XCTAssertEqual(recordings(), [])
    }

    func testTheHostHearsOfAStatusOncePerChange() async throws {
        let module = module(media(), readings: 3)
        var events = module.events.makeAsyncIterator()
        _ = await call(module, "start")
        try await until { module.state["elapsedMs"] == .number(300) }
        _ = await call(module, "cancel")
        var changes: [JSONValue] = []
        while changes.count < 2, let event = await events.next() {
            if event.event == "audioRecorder.statusChanged" { changes.append(event.data) }
        }
        XCTAssertEqual(changes, [
            .object(["status": .string("recording")]), .object(["status": .string("stopped")]),
        ])
    }

    func testCancelLeavesNothing() async {
        let media = media()
        let module = module(media)
        var result = await call(module, "cancel")
        XCTAssertEqual(result, .success(.object([:])))
        _ = await call(module, "start")
        _ = await call(module, "cancel")
        XCTAssertEqual(status(module), "stopped")
        assertNothingLeft(media)
        result = await call(module, "stop")
        XCTAssertEqual(code(result), .unavailable)
    }

    func testARecordingEndsAtItsLimitAndWaitsForStop() async throws {
        let media = media()
        let module = module(media, readings: 10)
        _ = await call(module, "start", ["maxDurationMs": .number(250)])
        try await until { self.status(module) == "stopped" }
        XCTAssertFalse(recorder.open)
        XCTAssertEqual(module.state["elapsedMs"], .number(250))
        _ = await call(module, "stop")
        XCTAssertEqual(media.items.first?.facts.durationMs, 250)
    }

    func testOneRecordingRunsAtATime() async {
        let module = module(media())
        _ = await call(module, "start")
        let second = await call(module, "start")
        XCTAssertEqual(code(second), .tooManyInFlight)
        XCTAssertEqual(status(module), "recording")
        XCTAssertEqual(recorder.starts, 1)
    }

    func testARefusedPermissionAndABusyMicrophoneAreErrors() async {
        let media = media()
        let module = module(media)
        recorder.allowed = false
        var result = await call(module, "start")
        XCTAssertEqual(code(result), .permissionDenied)
        XCTAssertEqual(status(module), "permission_denied")
        recorder.allowed = true
        recorder.refuses = true
        result = await call(module, "start")
        XCTAssertEqual(code(result), .platformError)
        XCTAssertEqual(status(module), "error")
        assertNothingLeft(media)
        recorder.refuses = false
        recorder.heard = false
        _ = await call(module, "start")
        result = await call(module, "stop")
        XCTAssertEqual(code(result), .platformError)
        XCTAssertEqual(status(module), "error")
        assertNothingLeft(media)
    }

    func testAPromptThatOutlivesTheShowStartsNothing() async {
        let media = media()
        let module = module(media)
        recorder.prompt = { module.endShow() }
        let result = await call(module, "start")
        XCTAssertEqual(code(result), .cancelled)
        XCTAssertEqual(recorder.starts, 0)
        assertNothingLeft(media)
    }

    func testTheEndOfTheShowClosesTheMicrophone() async {
        let media = media()
        let module = module(media)
        _ = await call(module, "start")
        module.endShow()
        XCTAssertEqual(status(module), "stopped")
        assertNothingLeft(media)
        // What the system says of the old recording is no news for a new one.
        let old = recorder.ended
        _ = await call(module, "start")
        old?(false)
        XCTAssertEqual(status(module), "recording")
        recorder.ended?(false)
        XCTAssertEqual(status(module), "error")
        assertNothingLeft(media)
    }

    func testTheBackgroundEndsARecordingAndKeepsIt() async {
        let media = media()
        let module = module(media)
        _ = await call(module, "start")
        clock.pass(400)
        module.inBackground(true)
        XCTAssertFalse(recorder.open)
        let refused = await call(module, "stop")
        XCTAssertNil(code(refused))
        XCTAssertEqual(media.items.first?.facts.durationMs, 400)
        let again = await call(module, "start")
        XCTAssertEqual(code(again), .unavailable)
        module.inBackground(false)
        _ = await call(module, "start")
        XCTAssertTrue(recorder.open)
    }

    func testAPatchThatTakesStopAwayEndsTheRecording() async throws {
        let media = media()
        let module = module(media)
        func spec(_ button: String, on: String = "{}") throws -> PrototypeSpec {
            try decodeSpec("""
            {"id":"p","window":{"placement":{"type":"fullscreen"}},"data":{},
             "requires":{"platform":["audioRecorder"],"permissions":[{"name":"microphone","purpose":"To record."}]},
             "platform":{"on":\(on)},
             "root":{"type":"column","children":[\(button)]}}
            """)
        }
        let stop = #"{"type":"platform","call":"audioRecorder.stop","args":{},"into":"/data/note"}"#
        _ = await call(module, "start")
        try module.patched(spec(#"{"type":"button","label":"Stop","onTap":[\#(stop)]}"#))
        XCTAssertEqual(status(module), "recording")
        try module.patched(spec(#"{"type":"text","text":"x"}"#, on: #"{"audioRecorder.statusChanged":[\#(stop)]}"#))
        XCTAssertEqual(status(module), "recording")
        try module.patched(spec(#"{"type":"text","text":"x"}"#))
        XCTAssertEqual(status(module), "stopped")
        assertNothingLeft(media)
    }

    func testAFullStoreRefusesTheRecording() async {
        let media = media(.init(items: 0))
        let module = module(media)
        _ = await call(module, "start")
        let result = await call(module, "stop")
        XCTAssertEqual(code(result), .platformError)
        XCTAssertEqual(status(module), "error")
        assertNothingLeft(media)
    }

    func testAHostAnswersWithItsOwnAudio() async throws {
        let media = media()
        let module = module(media)
        func add(_ mimeType: String) throws -> PrototypeMediaItem {
            let file = directory.appendingPathComponent(UUID().uuidString)
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try Data([7]).write(to: file)
            return try media.add(file, mimeType: mimeType, byteCount: 1, name: nil, facts: .init(durationMs: 40))
        }
        let (audio, picture) = try (add("audio/mpeg"), add("image/png"))
        func result(_ ids: String...) -> JSONValue { .object(["media": .array(ids.map(JSONValue.string))]) }
        let (start, stop) = ("audioRecorder.start", "audioRecorder.stop")
        for bad in [result(), result(audio.id, audio.id), result(picture.id), result("media:gone"), .object([:])] {
            XCTAssertNotNil(module.refusal(call: stop, result: bad))
        }
        XCTAssertNotNil(module.refusal(call: start, result: result(audio.id)))
        XCTAssertNil(module.refusal(call: start, result: .object([:])))
        XCTAssertNil(module.refusal(call: stop, result: result(audio.id)))

        _ = module.scripted(PlatformCall(callId: "1", call: start, args: [:]), result: .object([:]))
        XCTAssertEqual(status(module), "recording")
        XCTAssertEqual(recorder.starts, 0)
        _ = await call(module, "start")
        XCTAssertTrue(recorder.open)
        let got = module.scripted(PlatformCall(callId: "2", call: stop, args: [:]), result: result(audio.id))
        XCTAssertEqual(got, .success(audio.json))
        XCTAssertFalse(recorder.open)
        XCTAssertEqual(recordings(), [])
        XCTAssertEqual(module.state["elapsedMs"], .number(40))
    }

    /// The viewers build their registries without the recorder.
    func testOnlyAnAgentWithTheRecorderAdvertisesIt() {
        let with = PrototypePlatformRegistry(modules: [module(media())])
        XCTAssertTrue(with.capabilities.contains("prototype_platform_audioRecorder_v1"))
        XCTAssertNotNil(with.forPresentation().audioRecorder)
        XCTAssertFalse(PrototypeAgentProtocol.capabilities.contains("prototype_platform_audioRecorder_v1"))
        let without = PrototypePlatformRegistry(modules: PrototypeInjectedMediaModule.all(media()))
        XCTAssertFalse(without.capabilities.contains("prototype_platform_audioRecorder_v1"))
    }
}
