@testable import AutoMobilePrototypeAgentCore
import XCTest

/// A media library without media: `advance` is its only clock, and it counts what it holds.
@MainActor
private final class FakeVideoEngine: PrototypeVideoEngine {
    static let durationMs = 10000
    var offersPictureInPicture = false
    var hasPictureInPicture = true
    private(set) var players: [FakeVideoPlayer] = []
    /// The most players that were ever live at once.
    private(set) var peak = 0

    /// Players made and not released: each would hold a decoder on a device.
    var live: [FakeVideoPlayer] { players.filter { $0.releases == 0 } }

    func makePlayer(_ listener: any PrototypeVideoPlayerListener) -> any PrototypeVideoPlayer {
        let player = FakeVideoPlayer(listener)
        players.append(player)
        peak = max(peak, live.count)
        return player
    }
}

/// Downloads end when the test says so.
@MainActor
private final class FakeRemoteMedia: PrototypeRemoteMediaFetching {
    private var waiting: [String: CheckedContinuation<PrototypeMediaFile, any Error>] = [:]

    func fetch(_ url: String) async throws -> PrototypeMediaFile {
        try await withCheckedThrowingContinuation { waiting[url] = $0 }
    }

    /// Ends the download of `url` once a player asked for it, and lets the player hear of it.
    func answer(_ url: String, _ result: Result<PrototypeMediaFile, PrototypeRemoteMediaFailure>) async {
        for _ in 0 ..< 1000 where waiting[url] == nil { await Task.yield() }
        waiting.removeValue(forKey: url)?.resume(with: result.mapError { $0 })
        for _ in 0 ..< 100 { await Task.yield() }
    }
}

@MainActor
private final class FakeVideoPlayer: PrototypeVideoPlayer {
    private let listener: any PrototypeVideoPlayerListener
    private(set) var file: PrototypeMediaFile?
    private(set) var releases = 0
    private(set) var surface: AnyObject?
    private(set) var volume = 1.0
    private(set) var rate = 1.0
    private(set) var loop = false
    private(set) var seeks: [Int] = []
    private(set) var phase = PrototypeVideoPhase.loading
    private(set) var playing = false
    private(set) var positionMs = 0
    private(set) var aspect: Double?
    let buffering = false
    /// The system refuses its small window.
    var refusesSmall = false
    private(set) var small = false
    private(set) var smallOnLeave = false
    var durationMs: Int { phase == .loading ? -1 : FakeVideoEngine.durationMs }

    init(_ listener: any PrototypeVideoPlayerListener) { self.listener = listener }

    private func used() { XCTAssertEqual(releases, 0, "A released player was used") }

    func load(_ file: PrototypeMediaFile, startMs: Int) {
        used()
        self.file = file
        positionMs = startMs
    }

    /// The file is open and the first frame decoded.
    func ready() {
        phase = .ready
        aspect = 2
        listener.playerChanged()
    }

    func advance(_ ms: Int) {
        guard playing, phase == .ready else { return }
        positionMs += Int(Double(ms) * rate)
        guard positionMs >= FakeVideoEngine.durationMs else { return }
        if loop { positionMs %= FakeVideoEngine.durationMs } else {
            positionMs = FakeVideoEngine.durationMs
            phase = .ended
            listener.playerChanged()
            listener.playerEnded()
        }
    }

    func fail(_ code: PrototypeMediaError, _ note: String) { listener.playerFailed(code, note) }

    /// What a library still says after its release, on a message already queued.
    func late() {
        listener.playerChanged()
        listener.playerEnded()
        listener.playerFailed(.decode, "late")
    }

    func play() {
        used()
        playing = true
    }

    func pause() {
        used()
        playing = false
    }

    func seek(_ positionMs: Int) {
        used()
        seeks.append(positionMs)
        self.positionMs = positionMs
        if phase == .ended { phase = .ready }
    }

    func setRate(_ rate: Double) {
        used()
        self.rate = rate
    }

    func setVolume(_ volume: Double) {
        used()
        self.volume = volume
    }

    func setLoop(_ loop: Bool) {
        used()
        self.loop = loop
    }

    func show(_ surface: AnyObject?) {
        used()
        self.surface = surface
    }

    func startPictureInPicture() -> Bool {
        used()
        if refusesSmall { return false }
        window(true)
        return true
    }

    func stopPictureInPicture() {
        used()
        small = false
    }

    func followPictureInPicture(_ onLeave: Bool) {
        used()
        smallOnLeave = onLeave
    }

    /// The system opened the small window, or closed it; its close button pauses first.
    func window(_ active: Bool, restoring: Bool = false) {
        small = active
        if !active, !restoring { playing = false }
        listener.playerPictureInPicture(active, restoring: restoring)
    }

    func close() {
        releases += 1
        surface = nil
        playing = false
    }
}

@MainActor
final class PrototypeMediaModuleTests: XCTestCase {
    private static let clip = #""main":{"kind":"video","source":{"asset":"clip"}}"#
    private var engine = FakeVideoEngine()
    private var library = PrototypeMediaLibrary()

    private func upload(_ id: String, _ mimeType: String = "video/mp4") {
        library.put(id, PrototypeMediaFile(url: URL(fileURLWithPath: "/media/\(id)"), mimeType: mimeType))
    }

    private func spec(_ players: String, data: String = "{}") throws -> PrototypeSpec {
        try decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},
         "data":\(data),"media":{"players":{\(players)}},"root":{"type":"text","text":"x"}}
        """)
    }

    private func module(_ players: String? = nil, data: String = "{}") throws -> PrototypeMediaModule {
        engine = FakeVideoEngine()
        for id in ["clip", "a", "b", "c", "d", "e", "f"] where library.find(id) == nil {
            upload(id)
        }
        let module = PrototypeMediaModule(engine: engine, library: library, interval: nil)
        try module.configure(spec(players ?? Self.clip, data: data), fresh: true)
        return module
    }

    private func player(_ module: PrototypeMediaModule, _ id: String = "main") -> [String: JSONValue]? {
        module.state["players"]?.objectFields?[id]?.objectFields
    }

    @discardableResult
    private func call(
        _ module: PrototypeMediaModule, _ name: String, _ args: [String: JSONValue] = [:], player: String = "main"
    )
        async -> PlatformCallResult
    {
        await module.call(PlatformCall(
            callId: "1", call: "media.\(name)", args: args.merging(["player": .string(player)]) { $1 }
        ))
    }

    private func slot(_ id: String, _ fields: String = "") throws -> PrototypeVideoSlot {
        let json = #"{"source":{"asset":"\#(id)"}\#(fields)}"#
        return try PrototypeVideoSlot(
            playerId: id, video: JSONDecoder().decode(PrototypeVideoNode.self, from: Data(json.utf8))
        )
    }

    /// The events sent so far, up to those of a player that `keeping` is shown with and that has no file.
    private func drain(
        _ events: AsyncStream<PlatformEvent>, _ module: PrototypeMediaModule, keeping players: String = ""
    )
        async throws -> [PlatformEvent]
    {
        try module.configure(spec(players + #""end":{"kind":"video","source":{"asset":"gone"}}"#), fresh: false)
        var found: [PlatformEvent] = []
        for await event in events where event != .stateRefresh("media") {
            if event.data.objectFields?["player"] == .string("end") { break }
            found.append(event)
        }
        return found
    }

    func testPlaySeekPauseAndStopReachThePlayerAndTheState() async throws {
        let module = try module()
        let clip = try XCTUnwrap(engine.players.first)
        XCTAssertEqual(clip.file?.url.lastPathComponent, "clip")
        XCTAssertEqual(player(module)?["status"], .string("loading"))
        clip.ready()
        XCTAssertEqual(player(module)?["durationMs"], .number(10000))
        await call(module, "play")
        clip.advance(1000)
        XCTAssertTrue(module.tick())
        XCTAssertEqual(player(module)?["positionMs"], .number(1000))
        await call(module, "seek", ["positionMs": .number(99999)])
        await call(module, "seekBy", ["deltaMs": .number(-4000)])
        XCTAssertEqual(clip.seeks, [10000, 6000])
        await call(module, "toggle")
        XCTAssertFalse(clip.playing)
        XCTAssertFalse(module.tick())
        await call(module, "stop")
        XCTAssertEqual(player(module)?["positionMs"], .number(0))
    }

    private static let tracks = #"""
    ,"captions":[
      {"id":"en","language":"en","label":"English","source":{"data":"/data/cues"}},
      {"id":"es","language":"es","label":"Español","source":{"asset":"words"}},
      {"id":"bad","language":"fr","label":"Français","source":{"asset":"gone"}}]
    """#

    func testCaptionsComeFromDataOrAFileAndFollowThePosition() async throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID().uuidString).vtt")
        try Data("WEBVTT\n\n00:01.000 --> 00:02.000\n<i>Hola</i>\n".utf8).write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        library.put("words", PrototypeMediaFile(url: file, mimeType: "text/vtt"))
        let module = try module("", data: #"{"cues":[{"startMs":0,"endMs":1500,"text":"Hello"}]}"#)
        let slot = try slot("a", Self.tracks)
        module.enter(slot)
        let clip = try XCTUnwrap(engine.players.first)
        clip.ready()
        XCTAssertNil(slot.picture.caption, "captions start off")

        let on = await call(module, "setCaptions", ["track": .string("en")], player: "a")
        XCTAssertEqual(on, .success(.object([:])))
        XCTAssertEqual(slot.picture.caption, "Hello")
        XCTAssertEqual(player(module, "a")?["captionTrack"], .string("en"))
        try module.configure(
            spec("", data: #"{"cues":[{"startMs":0,"endMs":1500,"text":"Hi"}]}"#), fresh: false
        )
        XCTAssertEqual(slot.picture.caption, "Hi", "a write to /data shows")

        module.nextCaptions(slot)
        XCTAssertNil(slot.picture.caption)
        module.seek(slot, to: 1000)
        XCTAssertEqual(slot.picture.caption, "Hola")
        module.seek(slot, to: 2000)
        XCTAssertNil(slot.picture.caption)

        let unknown = await call(module, "setCaptions", ["track": .string("de")], player: "a")
        XCTAssertEqual(unknown, .failure(.invalidArgs, "unknown_track: de"))
        let unreadable = await call(module, "setCaptions", ["track": .string("bad")], player: "a")
        guard case .failure(.unavailable, _) = unreadable else { return XCTFail("\(unreadable)") }
        XCTAssertEqual(player(module, "a")?["captionTrack"], .string("es"), "a refusal changes nothing")
        module.nextCaptions(slot)
        XCTAssertEqual(player(module, "a")?["captionTrack"], .string(""), "one that can't be read is passed over")
    }

    func testOnePlayerFillsTheWindowAtATimeAsLongAsANodeDrawsIt() async throws {
        let module = try module()
        let events = module.events
        var shown: PrototypeVideoSlot?
        module.onFullscreen = { shown = $0 }
        let undrawn = await call(module, "enterFullscreen")
        XCTAssertEqual(undrawn, .failure(.unavailable, "no videoPlayer on screen shows 'main'"))

        let main = try PrototypeVideoSlot(
            playerId: "main", video: JSONDecoder().decode(PrototypeVideoNode.self, from: Data("{}".utf8))
        )
        let inline = NSObject(), over = NSObject()
        module.enter(main)
        module.draw(main, inline)
        await call(module, "enterFullscreen")
        XCTAssertTrue(shown === main)
        XCTAssertEqual(player(module)?["fullscreen"], .bool(true))
        let clip = try XCTUnwrap(engine.players.first)
        module.drawFull(main, over)
        XCTAssertTrue(clip.surface === over)
        module.drawFull(main, nil)
        XCTAssertTrue(clip.surface === inline)

        let other = try slot("a")
        module.enter(other)
        module.toggleFullscreen(other)
        XCTAssertTrue(shown === other)
        await call(module, "exitFullscreen")
        XCTAssertTrue(shown === other, "another player's call leaves it")
        module.leave(other)
        XCTAssertNil(shown)
        XCTAssertFalse(module.exitFullscreen())

        module.toggleFullscreen(main)
        XCTAssertTrue(module.exitFullscreen())
        module.toggleFullscreen(main)
        clip.fail(.decode, "broken")
        XCTAssertNil(shown, "a player that fails says so in its place")
        let failed = await call(module, "enterFullscreen")
        XCTAssertEqual(failed, .failure(.unavailable, "decode: broken"))
        let modes = try await drain(events, module, keeping: Self.clip + ",")
            .filter { $0.event == "media.fullscreenChanged" }
            .compactMap { event -> String? in
                guard let data = event.data.objectFields, case let .bool(full)? = data["fullscreen"] else { return nil }
                return "\(data["player"]?.stringValue ?? "") \(full)"
            }
        XCTAssertEqual(modes, [
            "main true", "main false", "a true", "a false", "main true", "main false", "main true", "main false",
        ])
    }

    private func small(_ module: PrototypeMediaModule) -> JSONValue? { player(module)?["pictureInPicture"] }

    func testOnlyAHostWithASmallWindowAdvertisesIt() async throws {
        let module = try module()
        let pip = PrototypeMediaModule.pictureInPictureCapability
        XCTAssertFalse(PrototypePlatformRegistry(modules: [module]).capabilities.contains(pip))
        try module.enter(slot("a"))
        XCTAssertFalse(module.hasPictureInPicture)
        engine.offersPictureInPicture = true
        XCTAssertTrue(PrototypePlatformRegistry(modules: [module]).capabilities.contains(pip))
        engine.hasPictureInPicture = false
        XCTAssertFalse(module.hasPictureInPicture, "as on the iPhone simulator")
        let refused = await call(module, "enterPictureInPicture", player: "a")
        XCTAssertEqual(refused, .failure(.unavailable, "the system refused picture-in-picture"))
    }

    func testAPlayerTakesTheSmallWindowAndGoesBack() async throws {
        let module = try module()
        engine.offersPictureInPicture = true
        let events = module.events
        let undrawn = await call(module, "enterPictureInPicture")
        XCTAssertEqual(undrawn, .failure(.unavailable, "no videoPlayer on screen shows 'main'"))
        let main = try PrototypeVideoSlot(
            playerId: "main", video: JSONDecoder().decode(PrototypeVideoNode.self, from: Data("{}".utf8))
        )
        module.enter(main)
        let clip = try XCTUnwrap(engine.players.first)
        clip.refusesSmall = true
        let refused = await call(module, "enterPictureInPicture")
        XCTAssertEqual(refused, .failure(.unavailable, "the system refused picture-in-picture"))
        clip.refusesSmall = false

        await call(module, "enterFullscreen")
        module.startPictureInPicture(main)
        XCTAssertEqual(small(module), .bool(true))
        XCTAssertEqual(player(module)?["fullscreen"], .bool(true), "it fills the window again afterwards")
        clip.window(false)
        XCTAssertEqual(small(module), .bool(false))
        module.startPictureInPicture(main)
        module.leave(main)
        XCTAssertFalse(clip.small, "a node that goes gives the window up")
        let modes = try await drain(events, module, keeping: Self.clip + ",")
            .filter { $0.event == "media.pictureInPictureChanged" }
            .map { $0.data.objectFields?["pictureInPicture"] }
        XCTAssertEqual(modes, [.bool(true), .bool(false), .bool(true), .bool(false)])
    }

    func testLeavingTheAppKeepsThePlayingVideoOfANodeThatAsksForIt() async throws {
        let module = try module()
        engine.offersPictureInPicture = true
        let main = try PrototypeVideoSlot(playerId: "main", video: JSONDecoder().decode(
            PrototypeVideoNode.self, from: Data(#"{"pictureInPicture":true}"#.utf8)
        ))
        let other = try slot("a")
        module.enter(main)
        module.enter(other)
        let clip = try XCTUnwrap(engine.players.first), plain = try XCTUnwrap(engine.players.last)
        module.toggle(other)
        XCTAssertFalse(clip.smallOnLeave || plain.smallOnLeave, "a paused one has nothing to go on with")
        await call(module, "play")
        XCTAssertTrue(clip.smallOnLeave && !plain.smallOnLeave)

        module.setForeground(false)
        XCTAssertTrue(clip.playing && !plain.playing)
        clip.window(true)
        await call(module, "pause")
        await call(module, "play")
        XCTAssertTrue(clip.playing, "the small window plays without the app")
        module.setForeground(true)
        XCTAssertFalse(clip.small, "being back closes it")
        XCTAssertTrue(clip.playing && plain.playing)

        module.setForeground(false)
        clip.window(true)
        clip.window(false, restoring: true)
        XCTAssertFalse(clip.playing)
        module.setForeground(true)
        XCTAssertTrue(clip.playing, "it goes on in the app")

        module.setForeground(false)
        clip.window(true)
        clip.window(false)
        module.setForeground(true)
        XCTAssertFalse(clip.playing, "the person closed it")
    }

    func testTrackIdsAreToldApartByTheirCodeUnits() async throws {
        let module = try module("", data: #"{"one":[{"startMs":0,"endMs":9,"text":"1"}],"#
            + #""two":[{"startMs":0,"endMs":9,"text":"2"}]}"#)
        let slot = try slot("a", #","captions":[{"id":"\u00e9","source":{"data":"/data/one"}},"#
            + #"{"id":"e\u0301","source":{"data":"/data/two"}}]"#)
        module.enter(slot)
        await call(module, "setCaptions", ["track": .string("e\u{301}")], player: "a")
        XCTAssertEqual(slot.picture.caption, "2")
        await call(module, "setCaptions", ["track": .string("\u{e9}")], player: "a")
        XCTAssertEqual(slot.picture.caption, "1")
    }

    func testRateVolumeMuteAndLoopReachThePlayerAndALoopNeverEnds() async throws {
        let module = try module()
        let clip = try XCTUnwrap(engine.players.first)
        clip.ready()
        await call(module, "setRate", ["rate": .number(2)])
        await call(module, "setVolume", ["volume": .number(0.5)])
        await call(module, "setLoop", ["loop": .bool(true)])
        await call(module, "setMuted", ["muted": .bool(true)])
        XCTAssertEqual(clip.volume, 0)
        await call(module, "setMuted", ["muted": .bool(false)])
        XCTAssertEqual(clip.volume, 0.5)
        // A change of the spec leaves what a call set alone.
        try module.configure(spec(Self.clip), fresh: false)
        await call(module, "play")
        clip.advance(6000)
        XCTAssertEqual(clip.positionMs, 2000)
        XCTAssertTrue(clip.playing)
    }

    func testTheEndIsOneStatusChangeAndOneEndedEventAndPlayStartsOver() async throws {
        let module = try module()
        let clip = try XCTUnwrap(engine.players.first)
        clip.ready()
        await call(module, "play")
        let events = module.events
        clip.advance(12000)
        let sent = try await drain(events, module, keeping: Self.clip + ",")
        XCTAssertEqual(sent.map(\.event), ["media.statusChanged", "media.ended"])
        XCTAssertEqual(sent.first?.data.objectFields?["positionMs"], .number(10000))
        await call(module, "play")
        XCTAssertEqual(player(module)?["status"], .string("ready"))
        XCTAssertEqual(clip.positionMs, 0)
        XCTAssertTrue(clip.playing)
    }

    func testAURLDownloadsFirstAndItsPlayerThenDoesWhatWasAskedMeanwhile() async throws {
        let remote = FakeRemoteMedia()
        engine = FakeVideoEngine()
        let module = PrototypeMediaModule(engine: engine, library: library, remote: remote, interval: nil)
        let main = #""main":{"kind":"video","source":{"data":"/data/u"}}"#
        func show(_ name: String) throws {
            try module.configure(spec(main, data: #"{"u":"https://example.com/\#(name)"}"#), fresh: false)
        }
        try show("bad")
        await remote.answer("https://example.com/bad", .failure(.init(code: .network, note: "gone away")))
        XCTAssertEqual(player(module)?["error"], .string("network"))
        try show("webm")
        await remote.answer("https://example.com/webm", .success(.init(url: URL(fileURLWithPath: "/w"), mimeType: "video/webm")))
        XCTAssertEqual(player(module)?["error"], .string("unsupported_format"))
        try show("slow")
        XCTAssertEqual(player(module)?["status"], .string("loading"))
        XCTAssertTrue(engine.players.isEmpty)
        try show("good")
        await call(module, "play")
        await call(module, "setRate", ["rate": .number(2)])
        let file = PrototypeMediaFile(url: URL(fileURLWithPath: "/cache/a"), mimeType: "video/mp4")
        await remote.answer("https://example.com/slow", .success(file))
        XCTAssertTrue(engine.players.isEmpty, "Nobody waits for that one any more")
        await remote.answer("https://example.com/good", .success(file))
        let loaded = try XCTUnwrap(engine.players.first)
        XCTAssertEqual(loaded.file, file)
        XCTAssertEqual(loaded.rate, 2)
        loaded.ready()
        XCTAssertTrue(loaded.playing)
        XCTAssertEqual(player(module)?["status"], .string("ready"))
        module.stop()
        XCTAssertEqual(loaded.releases, 1)
    }

    func testAPlayerFollowsThePickedVideoItsDataNamesAndNothingElseInData() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("simee-picks-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: directory) }
        let items = PrototypeDeviceMedia(directory: directory)
        func item(_ mimeType: String) throws -> String {
            let file = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            try Data([1]).write(to: file)
            return try items.add(file, mimeType: mimeType, byteCount: 1, name: nil, facts: .init(thumbnail: Data([9]))).id
        }
        library.items = items
        let main = #""main":{"kind":"video","source":{"data":"/data/pick"}}"#
        let module = try module(main)
        XCTAssertEqual(player(module)?["error"], .string("source_not_found"))
        func pick(_ id: String, _ more: String = "") throws {
            try module.configure(spec(main, data: #"{"pick":{"asset":"\#(id)"}\#(more)}"#), fresh: false)
        }
        let one = try item("video/mp4"), two = try item("audio/mp4")
        try pick(one)
        let first = try XCTUnwrap(engine.players.first)
        XCTAssertEqual(first.file?.url, items.file(one))
        XCTAssertNil(player(module)?["error"]?.stringValue)
        first.ready()
        await call(module, "play")
        try pick(one, #","other":1"#)
        XCTAssertTrue(first.playing)
        try pick(two)
        XCTAssertEqual(engine.players.count, 2)
        XCTAssertEqual(engine.players.last?.file, PrototypeMediaFile(
            url: try XCTUnwrap(items.file(two)), mimeType: "audio/mp4"
        ))
        XCTAssertEqual(player(module)?["playing"], .bool(false))
        XCTAssertEqual(player(module)?["positionMs"], .number(0))
        for id in try [item("image/png"), two + "/thumb"] {
            try pick(id)
            XCTAssertEqual(player(module)?["error"], .string("source_not_found"), id)
        }
    }

    func testWhatCannotPlayIsRefusedBeforeAPlayerExistsWithTheReason() async throws {
        upload("web", "video/webm")
        upload("ogg", "audio/ogg")
        let module = try module("""
        "url":{"kind":"video","source":{"url":"https://example.com/a.mp4"}},
        "far":{"kind":"video","source":{"data":"/data/far"}},
        "none":{"kind":"video","source":{"asset":"gone"}},
        "tone":{"kind":"audio","source":{"sample":"tone440"}},
        "web":{"kind":"video","source":{"asset":"web"}},
        "ogg":{"kind":"audio","source":{"asset":"ogg"}}
        """, data: #"{"far":"https://example.com/a.mp4"}"#)
        XCTAssertTrue(engine.players.isEmpty)
        for (id, code) in [
            "url": "blocked_egress", "far": "blocked_egress", "none": "source_not_found", "tone": "source_not_found",
            "web": "unsupported_format", "ogg": "unsupported_format",
        ] {
            XCTAssertEqual(player(module, id)?["error"], .string(code), id)
        }
        let web = await call(module, "play", player: "web")
        XCTAssertEqual(web, .failure(
            .unavailable,
            "unsupported_format: iOS can't open WebM files; upload an MP4 with H.264 or HEVC video and AAC audio"
        ))
        let ogg = await call(module, "play", player: "ogg")
        XCTAssertEqual(ogg, .failure(
            .unavailable,
            "unsupported_format: iOS can't open Ogg files; upload an MP4 with H.264 or HEVC video and AAC audio"
        ))
    }

    func testAFailedPlayerGivesUpItsDecoderAndIsTriedAgainOnlyByAnotherShow() throws {
        let module = try module()
        engine.players.first?.fail(.decode, "bad frame")
        XCTAssertTrue(engine.live.isEmpty)
        XCTAssertEqual(player(module)?["error"], .string("decode"))
        XCTAssertFalse(try module.configure(spec(Self.clip), fresh: false))
        XCTAssertEqual(engine.players.count, 1)
        try module.configure(spec(Self.clip), fresh: true)
        XCTAssertEqual(engine.live.count, 1)
        XCTAssertNil(player(module)?["error"])
    }

    func testAnotherShowKeepsAPlayersPositionAndAResetStartsItOver() async throws {
        let module = try module()
        let first = try XCTUnwrap(engine.players.first)
        first.ready()
        await call(module, "play")
        first.advance(700)
        XCTAssertTrue(module.tick())
        try module.configure(spec(Self.clip), fresh: true)
        XCTAssertEqual(engine.players.count, 1)
        XCTAssertEqual(player(module)?["positionMs"], .number(700))
        try module.configure(spec(Self.clip), fresh: true, startsOver: true)
        XCTAssertEqual(engine.players.count, 2)
        XCTAssertEqual(engine.live.count, 1)
        XCTAssertEqual(player(module)?["positionMs"], .number(0))
        XCTAssertEqual(player(module)?["playing"], .bool(false))
    }

    func testDismissReleasesEveryPlayerOnceAndNothingLateIsHeard() async throws {
        let module = try module()
        let view = NSObject()
        let inline = try slot("a", #","autoplay":true"#)
        module.enter(inline)
        module.draw(inline, view)
        XCTAssertTrue(engine.players.last?.surface === view)
        XCTAssertTrue(engine.players.last?.playing == true)
        module.configure(nil, fresh: true)
        XCTAssertEqual(engine.players.map(\.releases), [1, 1])
        let events = module.events
        engine.players.forEach { $0.late() }
        module.leave(inline)
        module.draw(inline, nil)
        module.stop()
        XCTAssertEqual(engine.players.map(\.releases), [1, 1])
        let sent = try await drain(events, module)
        XCTAssertEqual(sent, [])
    }

    func testTenShowsInARowLeaveNoPlayerBehind() throws {
        let module = try module()
        for _ in 0 ..< 10 {
            let inline = try slot("a", #","autoplay":true"#)
            try module.configure(spec(Self.clip), fresh: true)
            module.enter(inline)
            XCTAssertEqual(engine.live.count, 2)
            module.configure(nil, fresh: true)
            module.leave(inline)
            XCTAssertTrue(engine.live.isEmpty)
        }
        XCTAssertEqual(engine.peak, 2)
        XCTAssertEqual(Set(engine.players.map(\.releases)), [1])
    }

    func testANodesOwnPlayerGoesWithTheNodeAndADeclaredOneStays() throws {
        let module = try module()
        let inline = try slot("a", #","startMs":1500,"muted":true"#)
        module.enter(inline)
        module.enter(inline)
        XCTAssertEqual(engine.players.count, 2)
        XCTAssertEqual(engine.players.last?.positionMs, 1500)
        XCTAssertEqual(engine.players.last?.volume, 0)
        module.leave(inline)
        XCTAssertEqual(engine.players.map(\.releases), [0, 1])
        XCTAssertNil(player(module, "a"))
    }

    func testANodeDrawnBeforeTheSpecArrivesGetsItsPlayerWithIt() throws {
        let module = try module()
        module.configure(nil, fresh: true)
        let inline = try slot("a")
        module.enter(inline)
        XCTAssertTrue(engine.live.isEmpty)
        try module.configure(spec(Self.clip), fresh: true)
        XCTAssertEqual(engine.live.compactMap { $0.file?.url.lastPathComponent }, ["clip", "a"])
    }

    func testMorePlayersThanDecodersTakeTurnsTheLongestUnusedFirst() async throws {
        let module = try module()
        let slots = try ["a", "b", "c"].map { try slot($0) }
        slots.forEach(module.enter)
        XCTAssertEqual(engine.live.count, 3)
        await call(module, "play")
        engine.players.first?.ready()
        engine.players.first?.advance(700)
        module.toggle(slots[2])
        XCTAssertEqual(engine.players[1].releases, 1, "a gave way, not the one that plays")
        await call(module, "pause")
        module.toggle(slots[0])
        module.toggle(slots[1])
        XCTAssertEqual(player(module)?["status"], .string("idle"))
        await call(module, "play")
        XCTAssertEqual(engine.players.last?.positionMs, 700)
        XCTAssertEqual(engine.peak, 3)
    }

    func testInAFeedTheMostVisiblePlayerPlaysAndTheRestAreReleased() throws {
        let module = try module(#""other":{"kind":"video","source":{"url":"https://example.com/a"}}"#)
        let feed = try ["a", "b", "c", "d", "e", "f"].map { try slot($0, #","autoplay":"whenVisible""#) }
        feed.forEach(module.enter)
        XCTAssertTrue(engine.live.isEmpty, "nothing is visible yet")
        func show(_ shown: [Double]) {
            for (index, fraction) in shown.enumerated() {
                module.visible(feed[index], fraction, top: Double(index) * 100)
            }
        }
        func playing() -> [String] {
            engine.live.filter(\.playing).compactMap { $0.file?.url.lastPathComponent }
        }
        show([1, 0.3, 0, 0, 0, 0])
        XCTAssertEqual(playing(), ["a"])
        show([0, 0, 0.1, 0.9, 0, 0])
        XCTAssertEqual(playing(), ["d"])
        module.toggle(feed[3])
        module.visible(feed[3], 0.95, top: 290)
        XCTAssertEqual(playing(), [], "a pause by hand stands")
        show([0, 0, 0, 0, 0, 0])
        XCTAssertTrue(engine.live.isEmpty)
        XCTAssertLessThanOrEqual(engine.peak, 3)
    }

    func testNothingPlaysInTheBackgroundAndWhatDidGoesOn() async throws {
        let module = try module()
        await call(module, "play")
        module.setForeground(false)
        XCTAssertEqual(engine.players.first?.playing, false)
        module.setForeground(true)
        XCTAssertEqual(engine.players.first?.playing, true)
    }

    func testASimulatedEndOrErrorMovesThePlayerAndAStatusIsRefused() async throws {
        let module = try module()
        engine.players.first?.ready()
        await call(module, "play")
        func event(_ name: String, _ more: [String: JSONValue] = [:]) -> PlatformEvent {
            PlatformEvent(event: name, data: .object(more.merging(["player": .string("main")]) { $1 }))
        }
        XCTAssertTrue(module.simulate(event("media.ended")))
        XCTAssertEqual(player(module)?["positionMs"], .number(10000))
        XCTAssertFalse(module.simulate(event("media.error", ["code": .string("tired")])))
        XCTAssertTrue(module.simulate(event("media.error", ["code": .string("network")])))
        XCTAssertEqual(player(module)?["error"], .string("network"))
        XCTAssertFalse(module.simulate(event("media.statusChanged", ["advanceMs": .number(10)])))
        XCTAssertTrue(engine.live.isEmpty)
    }

    func testTheRegistryGivesEachPresentationItsOwnPlayersAndAdvertisesNoQueue() throws {
        _ = try module()
        let base = PrototypePlatformRegistry(modules: [
            PrototypeMediaModule(engine: engine, library: library, interval: nil),
        ])
        XCTAssertEqual(
            base.capabilities.filter { $0.contains("media") },
            ["prototype_platform_media_fullscreen_v1", "prototype_platform_media_v1"]
        )
        let one = base.forPresentation()
        XCTAssertFalse(one.modules["media"] as? PrototypeMediaModule === base.modules["media"] as? PrototypeMediaModule)
        XCTAssertTrue(try one.configureMedia(for: spec(Self.clip)))
        XCTAssertFalse(try one.configureMedia(for: spec(Self.clip), fresh: false))
        XCTAssertTrue(one.configureMedia(for: nil))
        XCTAssertTrue(engine.players.dropFirst().allSatisfy { $0.releases == 1 })
    }

    func testTheNodeReadsItsOwnFieldsAndItsPosterIsAnImage() throws {
        let spec = try decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},
         "root":{"type":"videoPlayer","id":"v","source":{"asset":"clip"},"poster":"still","controls":"none",
          "autoplay":"whenVisible","positionKey":"at","visibleThreshold":0.8,"resumePosition":false}}
        """)
        let video = try XCTUnwrap(spec.root.video)
        XCTAssertEqual(video.autoplay, .whenVisible)
        XCTAssertEqual(video.positionKey, "at")
        XCTAssertEqual(video.visibleThreshold, 0.8)
        XCTAssertFalse(video.resumePosition)
        var images: Set<String> = []
        spec.root.collectAssets(into: &images)
        XCTAssertEqual(images, ["still"])
        XCTAssertEqual(
            prototypeAccessibilityGrouping(type: "videoPlayer", tappable: false),
            .contain,
            "its buttons keep their tags"
        )
        XCTAssertEqual(PrototypeVideoNode.time(75000), "1:15")
        let window = CGRect(x: 0, y: 0, width: 100, height: 100)
        XCTAssertEqual(PrototypeVideoNode.shownFraction(CGRect(x: 0, y: 75, width: 100, height: 50), in: window), 0.5)
        XCTAssertEqual(PrototypeVideoNode.shownFraction(CGRect(x: 0, y: 200, width: 100, height: 50), in: window), 0)
    }

    func testThePositionMirrorWritesThePlayersClockAndSeeksToARestedValue() {
        var mirror = PrototypePositionMirror(0)
        XCTAssertEqual(mirror.write(250), 250)
        XCTAssertNil(mirror.write(500), "the state doesn't show the last one yet")
        XCTAssertFalse(mirror.changed(250))
        XCTAssertEqual(mirror.write(500), 500)
        XCTAssertFalse(mirror.changed(500))
        XCTAssertTrue(mirror.changed(4000), "a slider moved it")
        XCTAssertNil(mirror.write(750), "a held key isn't written")
        mirror.rested(4000)
        XCTAssertEqual(mirror.write(4100), 4100)
    }
}
