import Foundation
import Observation

/// One player as its node draws it.
struct PrototypeVideoPicture: Equatable {
    var status = "idle"
    var playing = false
    var positionMs = 0
    var durationMs = -1
    var aspect: Double?
    /// Playback began since the player was loaded, so the poster is over.
    var started = false
    var note: String?
    /// The id of the caption track that is on, or empty, and its text at this position.
    var captionTrack = ""
    var caption: String?
}

/// One `videoPlayer` node on screen. It names a declared player, or carries a source for a player that
/// lives as long as the node does.
@MainActor
@Observable
final class PrototypeVideoSlot {
    @ObservationIgnored let playerId: String
    @ObservationIgnored let video: PrototypeVideoNode
    /// What the node's parts are named after, for the full-screen layer, which draws outside of it.
    @ObservationIgnored var tag: String?
    fileprivate(set) var picture = PrototypeVideoPicture()
    @ObservationIgnored fileprivate weak var surface: AnyObject?
    /// The full-screen layer's view while there is one; the player draws there rather than here.
    @ObservationIgnored fileprivate weak var fullSurface: AnyObject?
    fileprivate var drawn: AnyObject? { fullSurface ?? surface }
    @ObservationIgnored fileprivate var fraction = 0.0
    @ObservationIgnored fileprivate var top = 0.0

    init(playerId: String, video: PrototypeVideoNode) {
        self.playerId = playerId
        self.video = video
    }
}

/// The `media` module (#4078), the twin of Kotlin's `PrototypeMediaSession`: players on a
/// `PrototypeVideoEngine`, for the spec's `media.players` and for `videoPlayer` nodes with a source of
/// their own. A video over the whole window is another capability, which it has, and one in the system's small
/// window is a third, which the engine's host decides; a queue is one it doesn't.
///
/// At most `PrototypeMediaPool.maxActiveDecoders` players exist in the engine at once: another one takes
/// the place of the one used longest ago, a paused one first. A player that lost its place keeps its
/// position and loads again when it is next played.
@MainActor
final class PrototypeMediaModule: PrototypePlatformModule {
    static let moduleName = "media"
    let name = PrototypeMediaModule.moduleName
    let capability = "prototype_platform_media_v1"
    let supportsSimulation = true
    nonisolated static let fullscreenCapability = "prototype_platform_media_fullscreen_v1"

    /// Only an app of its own has it: the agent's overlay would need the background mode of the app it is in.
    nonisolated static let pictureInPictureCapability = "prototype_platform_media_pip_v1"

    /// What it can do beside `capability`.
    var moreCapabilities: [String] {
        [Self.fullscreenCapability] + (engine.offersPictureInPicture ? [Self.pictureInPictureCapability] : [])
    }

    var hasPictureInPicture: Bool { engine.offersPictureInPicture && engine.hasPictureInPicture }

    /// Whether a node asks for the button that `pictureInPictureCapability` gates.
    nonisolated static func asksForPictureInPicture(_ node: [String: JSONValue]) -> Bool {
        node["type"] == .string("videoPlayer") && node["pictureInPicture"] == .bool(true)
    }

    /// Whether a node asks for the button that `fullscreenCapability` gates.
    nonisolated static func asksForFullscreen(_ node: [String: JSONValue]) -> Bool {
        node["type"] == .string("videoPlayer") && node["fullscreen"] == .bool(true)
    }

    /// Told the node whose player fills the window, or nil.
    var onFullscreen: ((PrototypeVideoSlot?) -> Void)?
    /// The one player over the whole window, as long as a node draws it.
    private var full: Entry?
    /// The one player in the system's small window.
    private var small: Entry?

    private let engine: any PrototypeVideoEngine
    private let library: PrototypeMediaLibrary
    /// What downloads media from a URL; without it a player refuses one.
    private let remote: (any PrototypeRemoteMediaFetching)?
    /// How often a playing player's position is read; nil leaves it to `tick()`.
    private let interval: Duration?
    /// Milliseconds, for the simulated cast receiver.
    private let clock: () -> Int
    private var entries: [Entry] = []
    private var data: [String: JSONValue]?
    private var configured = false
    /// Nodes on screen whose player isn't known yet.
    private var waiting: [PrototypeVideoSlot] = []
    private var uses = 0
    private var foreground = true
    private var ticker: Task<Void, Never>?
    /// The feed player that visibility started; a pause by hand stands until another one starts.
    private weak var feedPlaying: Entry?
    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0

    init(
        engine: any PrototypeVideoEngine, library: PrototypeMediaLibrary,
        remote: (any PrototypeRemoteMediaFetching)? = nil, interval: Duration? = .milliseconds(250),
        clock: @escaping () -> Int = { Int(ProcessInfo.processInfo.systemUptime * 1000) }
    ) {
        self.clock = clock
        self.engine = engine
        self.library = library
        self.remote = remote
        self.interval = interval
    }

    /// A fresh copy: the players of one presentation are its own.
    func forPresentation() -> PrototypeMediaModule {
        PrototypeMediaModule(
            engine: engine, library: library, remote: remote, interval: interval, clock: clock
        )
    }

    func availability() -> PlatformAvailability { .ready }

    var events: AsyncStream<PlatformEvent> {
        let (stream, continuation) = AsyncStream<PlatformEvent>.makeStream(bufferingPolicy: .bufferingNewest(64))
        let id = nextSubscriber
        nextSubscriber += 1
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.subscribers[id] = nil }
        }
        return stream
    }

    /// One player. It hears its native player through a `Listener`, so a late word is told apart.
    @MainActor
    private final class Entry {
        let id: String
        let source: JSONValue?
        /// The node an inline player belongs to; nil for one of the spec's `media.players`.
        let owner: PrototypeVideoSlot?
        /// The node that draws it now: the owner, or the last one that names a declared player.
        var slot: PrototypeVideoSlot?
        var player: (any PrototypeVideoPlayer)?
        var listener: Listener?
        /// What its source named when it was last looked up.
        var found: PrototypePlayableMedia?
        var used = 0
        var picture = PrototypeVideoPicture()
        var buffering = false
        var error: PrototypeMediaError?
        var rate = 1.0
        var volume = 1.0
        var muted = false
        var loop = false
        /// The declaration's `loop`, so a `setLoop` stands until the spec says something else.
        var declaredLoop: Bool?
        /// Playing when the app left the foreground, so it goes on when it is back.
        var interrupted = false
        /// On the simulated cast receiver (#4091), which takes no decoder and plays off screen too.
        var casting = false
        /// The tracks of the node that drew it last, and the cues of the one that is on.
        var captions: [JSONValue] = []
        var cues: [PrototypeCaptions.Cue] = []
        /// The status and `playing` last reported.
        var reported = ("idle", false)

        init(_ id: String, _ source: JSONValue?, owner: PrototypeVideoSlot?) {
            self.id = id
            self.source = source
            self.owner = owner
            slot = owner
        }

        var loudness: Double { muted ? 0 : volume }
    }

    @MainActor
    private final class Listener: PrototypeVideoPlayerListener {
        weak var module: PrototypeMediaModule?
        weak var entry: Entry?

        init(_ module: PrototypeMediaModule, _ entry: Entry) {
            self.module = module
            self.entry = entry
        }

        private var current: (PrototypeMediaModule, Entry)? {
            guard let module, let entry, entry.listener === self, entry.player != nil else { return nil }
            return (module, entry)
        }

        func playerChanged() {
            guard let (module, entry) = current else { return }
            module.read(entry)
            module.settle()
        }

        func playerEnded() {
            guard let (module, entry) = current else { return }
            module.read(entry)
            module.report(entry)
            module.emit("media.ended", entry)
            module.settle()
        }

        func playerFailed(_ code: PrototypeMediaError, _ note: String) {
            guard let (module, entry) = current else { return }
            module.fail(entry, code, note)
            module.settle()
        }

        func playerPictureInPicture(_ active: Bool, restoring: Bool) {
            guard let (module, entry) = current else { return }
            module.windowChanged(entry, active, restoring: restoring)
            module.settle()
        }
    }

    func stop() { configure(nil, fresh: false) }

    // MARK: The spec and its nodes

    /// Loads the spec's players that are new and releases the ones it no longer declares; with no spec
    /// every player goes, whatever is still on screen. `fresh` is a show rather than a change of what is
    /// shown, and gives a player whose file was missing another try. Returns whether the state changed.
    @discardableResult
    func configure(_ spec: PrototypeSpec?, fresh: Bool, startsOver: Bool = false) -> Bool {
        let before = state
        guard let spec else {
            entries.forEach(remove)
            waiting = []
            data = nil
            configured = false
            return state != before
        }
        data = spec.data
        let declared = spec.media?.objectFields?["players"]?.objectFields ?? [:]
        for entry in entries where entry.owner == nil
            && (startsOver || entry.source != declared[entry.id]?.objectFields?["source"])
        {
            if let slot = entry.slot { waiting.append(slot) }
            remove(entry)
        }
        followData()
        for (id, value) in declared.sorted(by: { $0.key < $1.key }) {
            guard let declaration = value.objectFields else { continue }
            let known = entries.first { $0.owner == nil && $0.id == id }
            let entry = known ?? Entry(id, declaration["source"], owner: nil)
            let loop = declaration["loop"] == .bool(true)
            if known == nil { entries.append(entry) }
            if entry.declaredLoop != loop {
                entry.declaredLoop = loop
                setLoop(entry, loop)
            }
            if fresh, entry.error != nil {
                entry.error = nil
                entry.picture.note = nil
                entry.picture.status = "idle"
            }
            if entry.player == nil, entry.error == nil, held < Self.decoders { _ = hold(entry) }
        }
        entries.forEach(followCaptions)
        configured = true
        let nodes = waiting
        waiting = []
        nodes.forEach(admit)
        publish()
        return state != before
    }

    /// A player whose source is in `/data` loads again when it names another file, as when a video was
    /// just picked; one whose value stays keeps playing.
    private func followData() {
        for entry in entries where entry.source?.objectFields?["data"] != nil {
            guard let found = entry.found,
                  resolve(entry) != found
            else { continue }
            drop(entry)
            entry.found = nil
            entry.error = nil
            entry.interrupted = false
            entry.picture.status = "idle"
            entry.picture.note = nil
            entry.picture.positionMs = 0
            entry.picture.durationMs = -1
            entry.picture.aspect = nil
            if entry.slot?.video.autoplay == .on { play(entry) }
            else if held < Self.decoders { _ = hold(entry) }
        }
    }

    /// A node came on screen: its player loads, and plays when the node says so. Idempotent.
    func enter(_ slot: PrototypeVideoSlot) {
        guard !waiting.contains(where: { $0 === slot }), !entries.contains(where: { $0.slot === slot }) else { return }
        admit(slot)
        settle()
    }

    private func admit(_ slot: PrototypeVideoSlot) {
        let video = slot.video
        let entry: Entry?
        if !configured { entry = nil }
        else if video.source != nil {
            let own = Entry(slot.playerId, video.source, owner: slot)
            entries.append(own)
            entry = own
        } else { entry = entries.last { $0.owner == nil && $0.id == slot.playerId } }
        guard let entry else {
            waiting.append(slot)
            return
        }
        entry.slot = slot
        if full === entry { onFullscreen?(slot) }
        entry.captions = video.captions
        followCaptions(entry)
        if let muted = video.muted { entry.muted = muted }
        if let loop = video.loop { setLoop(entry, loop) }
        if entry.picture.positionMs == 0, !entry.picture.started, video.startMs > 0 {
            entry.picture.positionMs = video.startMs
            entry.player?.seek(video.startMs)
        }
        entry.player?.setVolume(entry.loudness)
        entry.player?.show(slot.drawn)
        switch video.autoplay {
        case .on: play(entry)
        case .whenVisible: allocateFeed()
        case .off: if entry.player == nil, held < Self.decoders { _ = hold(entry) }
        }
    }

    /// The node left the screen: its own player is released, a declared one plays on undrawn.
    func leave(_ slot: PrototypeVideoSlot) {
        waiting.removeAll { $0 === slot }
        slot.fullSurface = nil
        for entry in entries where entry.slot === slot {
            if full === entry { fill(nil) }
            if small === entry { shrink(nil) }
            if entry.owner != nil { remove(entry) }
            else {
                entry.slot = nil
                entry.player?.show(nil)
            }
        }
        allocateFeed()
        settle()
    }

    /// The node's view exists, or is gone when `surface` is nil.
    func draw(_ slot: PrototypeVideoSlot, _ surface: AnyObject?) {
        slot.surface = surface
        entries.first { $0.slot === slot }?.player?.show(slot.drawn)
    }

    /// The full-screen layer's view for `slot` exists, or is gone when `surface` is nil.
    func drawFull(_ slot: PrototypeVideoSlot, _ surface: AnyObject?) {
        slot.fullSurface = surface
        entries.first { $0.slot === slot }?.player?.show(slot.drawn)
    }

    /// How much of a `whenVisible` node shows, and where it is: the topmost wins a tie.
    func visible(_ slot: PrototypeVideoSlot, _ fraction: Double, top: Double) {
        guard slot.fraction != fraction || slot.top != top else { return }
        slot.fraction = fraction
        slot.top = top
        allocateFeed()
        settle()
    }

    private func allocateFeed() {
        let feed = entries.filter { $0.slot?.video.autoplay == .whenVisible }
            .sorted { ($0.slot?.top ?? 0) < ($1.slot?.top ?? 0) }
        guard !feed.isEmpty else {
            feedPlaying = nil
            return
        }
        // The pool names its players; two rows of a repeat share a node id, so the index is the name.
        func plan(_ threshold: Double) -> PrototypeMediaPool.Allocation {
            PrototypeMediaPool.allocate(.init(
                mode: .list,
                items: feed.enumerated()
                    .map { .init(id: "\($0.offset)", visibleFraction: $0.element.slot?.fraction ?? 0) },
                visibleThreshold: threshold,
                held: feed.indices.filter { feed[$0].player != nil }.map(String.init)
            ))
        }
        func named(_ id: String?) -> Entry? { id.flatMap(Int.init).map { feed[$0] } }
        // Each node has a threshold of its own, and only the most visible one's counts.
        let threshold = named(plan(0).play)?.slot?.video.visibleThreshold
        let plan = plan(threshold ?? PrototypeMediaPool.defaultVisibleThreshold)
        plan.release.compactMap(named).forEach { drop($0) }
        let next = named(plan.play)
        if next !== feedPlaying {
            if let feedPlaying { pause(feedPlaying) }
            feedPlaying = next
            if let next {
                if let video = next.slot?.video, !video.resumePosition { seek(next, video.startMs) }
                play(next)
            }
        }
        for entry in plan.preload.compactMap(named) where entry.player == nil {
            _ = hold(entry)
        }
    }

    // MARK: Players

    private static let decoders = PrototypeMediaPool.maxActiveDecoders

    private var held: Int { entries.count { $0.player != nil && !$0.casting } }

    private func resolve(_ entry: Entry) -> PrototypePlayableMedia {
        PrototypePlayableMedia.resolve(entry.source, data: data, urls: remote != nil, library: library)
    }

    /// `entry`'s player, loaded at its position when it had none; nil when it can't play.
    private func hold(_ entry: Entry) -> (any PrototypeVideoPlayer)? {
        uses += 1
        entry.used = uses
        if let player = entry.player { return player }
        guard entry.error == nil else { return nil }
        if entry.casting { return receive(entry) }
        let file: PrototypeMediaFile
        let found = resolve(entry)
        entry.found = found
        switch found {
        case let .refused(code, note):
            fail(entry, code, note)
            return nil
        case let .playable(found): file = found
        }
        while held >= Self.decoders {
            let other = entries.filter { $0.player != nil && !$0.casting }.min {
                (self.rank($0), $0.used) < (self.rank($1), $1.used)
            }
            guard let other else { break }
            drop(other)
        }
        let listener = Listener(self, entry)
        let player: any PrototypeVideoPlayer = if let remote, !file.url.isFileURL {
            PrototypeRemoteVideoPlayer(engine: engine, remote: remote, listener: listener)
        } else { engine.makePlayer(listener) }
        entry.listener = listener
        entry.player = player
        player.setVolume(entry.loudness)
        player.setRate(entry.rate)
        player.setLoop(entry.loop)
        player.show(entry.slot?.drawn)
        player.load(file, startMs: entry.picture.positionMs)
        read(entry)
        return entry.player
    }

    private func receive(_ entry: Entry) -> any PrototypeVideoPlayer {
        let player = PrototypeCastReceiverPlayer(length: entry.picture.durationMs, now: clock)
        entry.listener = nil
        entry.player = player
        player.setRate(entry.rate)
        player.setLoop(entry.loop)
        player.seek(entry.picture.positionMs)
        read(entry)
        return player
    }

    // MARK: Casting (#4091)

    /// Told the player that went away while it was cast.
    var onCastLost: ((String) -> Void)?

    /// Whether `id`'s source is one a receiver can fetch; nil when there is no such player.
    func castable(_ id: String) -> Bool? {
        guard let entry = find(id) else { return nil }
        // Only an http(s) URL is something a receiver can fetch, whether this device can or not.
        guard case let .playable(file) = PrototypePlayableMedia.resolve(
            entry.source, data: data, urls: true, library: PrototypeMediaLibrary()
        ) else { return false }
        return !file.url.isFileURL
    }

    /// Plays `id` on the simulated receiver from here on; returns its position.
    func startCast(_ id: String) -> Int {
        guard let entry = find(id) else { return 0 }
        if entry.casting { return entry.picture.positionMs }
        let plays = entry.picture.playing || entry.interrupted
        if full === entry { fill(nil) }
        drop(entry)
        if entry.error != nil {
            entry.error = nil
            entry.picture.note = nil
            entry.picture.status = "idle"
        }
        entry.casting = true
        if plays { play(entry) } else { _ = hold(entry) }
        settle()
        return entry.picture.positionMs
    }

    func seekCast(_ id: String, to positionMs: Int) {
        guard let entry = entries.first(where: { $0.casting && $0.id == id }) else { return }
        seek(entry, positionMs)
        settle()
    }

    /// Brings `id` back to this device, paused when `paused`; returns its position.
    func endCast(_ id: String, pause paused: Bool) -> Int {
        guard let entry = entries.first(where: { $0.casting && $0.id == id }) else { return 0 }
        read(entry)
        let plays = entry.picture.playing && !paused
        drop(entry)
        entry.casting = false
        let position = entry.picture.positionMs
        // This app may not be able to play what the receiver could: the player says so again.
        if held < Self.decoders { _ = hold(entry) }
        if plays { play(entry) }
        settle()
        return position
    }

    /// The small window's player is the last to lose its place, and a playing one goes after a paused one.
    private func rank(_ entry: Entry) -> Int { small === entry ? 2 : entry.picture.playing ? 1 : 0 }

    /// Takes over what the engine says of `entry`'s player.
    private func read(_ entry: Entry) {
        guard let now = entry.player else { return }
        entry.picture.status = now.phase.rawValue
        entry.picture.playing = now.playing && now.phase != .ended
        entry.buffering = now.buffering
        if now.durationMs >= 0 { entry.picture.durationMs = now.durationMs }
        let end = entry.picture.durationMs
        entry.picture.positionMs = now.phase == .ended && end >= 0 ? end : now.positionMs
        if let aspect = now.aspect { entry.picture.aspect = aspect }
        if entry.picture.playing { entry.picture.started = true }
    }

    /// Frees the decoder and the surface; the entry stays, to load again.
    private func drop(_ entry: Entry) {
        guard let player = entry.player else { return }
        read(entry)
        if small === entry { shrink(nil) }
        entry.listener = nil
        entry.player = nil
        player.close()
        entry.picture.playing = false
        entry.picture.started = false
        entry.buffering = false
        if entry.picture.status != "ended" { entry.picture.status = "idle" }
    }

    private func remove(_ entry: Entry) {
        if full === entry { fill(nil) }
        drop(entry)
        entries.removeAll { $0 === entry }
        if feedPlaying === entry { feedPlaying = nil }
        // After it is gone, so that ending its session loads nothing for it.
        if entry.casting { onCastLost?(entry.id) }
    }

    private func fail(_ entry: Entry, _ code: PrototypeMediaError, _ note: String) {
        drop(entry)
        // The node says what is wrong, in its place.
        if full === entry { fill(nil) }
        entry.picture.status = "error"
        entry.picture.note = note
        entry.error = code
        NSLog("Prototype media player %@: %@, %@", entry.id, code.rawValue, note)
        report(entry)
        emit("media.error", entry, ["code": .string(code.rawValue)])
    }

    private func play(_ entry: Entry) {
        if entry.picture.status == "ended" {
            entry.picture.positionMs = 0
            entry.picture.status = "ready"
            entry.player?.seek(0)
        }
        guard let player = hold(entry) else { return }
        let shown = foreground || small === entry || entry.casting
        entry.interrupted = !shown
        if shown { player.play() }
        read(entry)
    }

    private func pause(_ entry: Entry) {
        entry.interrupted = false
        entry.player?.pause()
        read(entry)
    }

    private func seek(_ entry: Entry, _ positionMs: Int) {
        guard entry.error == nil else { return }
        let end = entry.picture.durationMs >= 0 ? entry.picture.durationMs : Int.max
        let target = min(max(0, positionMs), end)
        entry.player?.seek(target)
        read(entry)
        // The engine reports the seek later; the state says at once where the player was sent.
        entry.picture.positionMs = target
        if entry.player == nil, entry.picture.status == "ended", target < end { entry.picture.status = "idle" }
    }

    /// Puts `entry`'s picture over the whole window, in place of any other; nil puts it back.
    private func fill(_ entry: Entry?) {
        let before = full
        guard before !== entry else { return }
        full = entry
        onFullscreen?(entry?.slot)
        if let before { emit("media.fullscreenChanged", before, ["fullscreen": .bool(false)]) }
        if let entry { emit("media.fullscreenChanged", entry, ["fullscreen": .bool(true)]) }
    }

    /// Notes that `entry` has the small window now, in place of any other; nil that none has, which closes it.
    private func shrink(_ entry: Entry?) {
        let before = small
        guard before !== entry else { return }
        small = entry
        if let before {
            before.player?.stopPictureInPicture()
            emit("media.pictureInPictureChanged", before, ["pictureInPicture": .bool(false)])
        }
        if let entry { emit("media.pictureInPictureChanged", entry, ["pictureInPicture": .bool(true)]) }
    }

    /// The system opened or closed `entry`'s small window.
    private func windowChanged(_ entry: Entry, _ active: Bool, restoring: Bool) {
        read(entry)
        if active {
            // The person has the window's own pause button from here on.
            entry.interrupted = false
            shrink(entry)
        } else if small === entry {
            shrink(nil)
            if !foreground {
                // Closed: it stays paused. Back to the app: it goes on there.
                let goesOn = restoring && entry.picture.playing
                pause(entry)
                entry.interrupted = goesOn
            }
        }
    }

    /// The player that goes on in the small window when the person leaves the app.
    private func leaving() -> Entry? {
        func stays(_ entry: Entry) -> Bool { entry.picture.playing && entry.slot?.video.pictureInPicture == true }
        guard hasPictureInPicture else { return nil }
        if let small { return small }
        if let full, stays(full) { return full }
        return entries.last(where: stays)
    }

    /// Why `entry` can't have the small window, or nil when it does or soon will.
    private func enterPictureInPicture(_ entry: Entry) -> PlatformCallResult? {
        if let refusal = stuck(entry) { return refusal }
        if small === entry { return nil }
        if hasPictureInPicture, hold(entry)?.startPictureInPicture() == true { return nil }
        return .failure(.unavailable, "the system refused picture-in-picture")
    }

    /// Why `entry` can't fill the window, or nil when it now does.
    private func enterFullscreen(_ entry: Entry) -> PlatformCallResult? {
        if let refusal = stuck(entry) { return refusal }
        fill(entry)
        return nil
    }

    /// Why `entry`'s picture can't leave its place, or nil.
    private func stuck(_ entry: Entry) -> PlatformCallResult? {
        if let code = entry.error {
            return .failure(.unavailable, "\(code.rawValue): \(entry.picture.note ?? "")")
        }
        guard entry.slot != nil else {
            return .failure(.unavailable, "no videoPlayer on screen shows '\(entry.id)'")
        }
        return nil
    }

    private func setLoop(_ entry: Entry, _ loop: Bool) {
        entry.loop = loop
        entry.player?.setLoop(loop)
    }

    // MARK: Captions

    /// Turns the track `id` on, or captions off when it is empty. Returns why it can't, or nil.
    private func choose(_ entry: Entry, _ id: String) -> PlatformCallResult? {
        let track = Self.track(entry, id)
        guard track != nil || id.isEmpty else { return .failure(.invalidArgs, "unknown_track: \(id)") }
        guard let cues = track.map(self.cues) ?? [] else {
            return .failure(
                .unavailable,
                "the captions '\(id)' can't be read: an upload must be WebVTT, and data an array of cues"
            )
        }
        entry.picture.captionTrack = id
        entry.cues = cues
        return nil
    }

    /// Ids are told apart by their code units, as Kotlin and the contract do; Swift's `==` takes the
    /// two spellings of an accented letter for one.
    private static func track(_ entry: Entry, _ id: String) -> JSONValue? {
        entry.captions.first { trackId($0)?.utf16.elementsEqual(id.utf16) == true }
    }

    private static func trackId(_ track: JSONValue) -> String? { track.objectFields?["id"]?.stringValue }

    private func cues(_ track: JSONValue) -> [PrototypeCaptions.Cue]? {
        let source = track.objectFields?["source"]?.objectFields
        if let path = source?["data"]?.stringValue {
            return PrototypeCaptions.cues(PrototypeDataWrite.pointer(ofPath: path)
                .flatMap { PrototypeDataPointer.resolve(data, pointer: $0) })
        }
        return source?["asset"]?.stringValue.flatMap(library.captions).flatMap(PrototypeCaptions.webVtt)
    }

    /// The tracks or `/data` changed: the one that is on is read again, or goes off with its track.
    private func followCaptions(_ entry: Entry) {
        guard !entry.picture.captionTrack.isEmpty else { return }
        let track = Self.track(entry, entry.picture.captionTrack)
        if track == nil { entry.picture.captionTrack = "" }
        entry.cues = track.flatMap(cues) ?? []
    }

    // MARK: State and events

    /// Reports `media.statusChanged` if the status or `playing` moved since it last did.
    private func report(_ entry: Entry) {
        let picture = entry.picture
        guard entry.reported != (picture.status, picture.playing) else { return }
        entry.reported = (picture.status, picture.playing)
        emit("media.statusChanged", entry, [
            "status": .string(picture.status), "playing": .bool(picture.playing),
            "positionMs": .number(Double(picture.positionMs)),
        ])
    }

    private func emit(_ event: String, _ entry: Entry, _ more: [String: JSONValue] = [:]) {
        send(PlatformEvent(event: event, data: .object(more.merging(["player": .string(entry.id)]) { $1 })))
    }

    private func send(_ event: PlatformEvent) {
        for subscriber in subscribers.values {
            subscriber.yield(event)
        }
    }

    /// Reports what changed, hands each node its picture and keeps the clock going while one plays.
    private func publish() {
        for entry in entries {
            report(entry)
            entry.picture.caption = PrototypeCaptions.shown(entry.cues, at: entry.picture.positionMs)
            if let slot = entry.slot, slot.picture != entry.picture { slot.picture = entry.picture }
        }
        let next = leaving()
        entries.forEach { $0.player?.followPictureInPicture($0 === next) }
        guard ticker == nil, let interval, entries.contains(where: \.picture.playing) else { return }
        ticker = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: interval)
                guard let self, tick() else { break }
            }
            self?.ticker = nil
        }
    }

    /// `publish`, and the runtime reads the new state too.
    private func settle() {
        publish()
        send(.stateRefresh(name))
    }

    /// Reads the players that play. False once none does.
    @discardableResult
    func tick() -> Bool {
        let playing = entries.filter(\.picture.playing)
        guard !playing.isEmpty else { return false }
        for entry in playing {
            read(entry)
            // The receiver calls no listener, so its end is found here.
            if entry.casting, entry.picture.status == "ended" { emit("media.ended", entry) }
        }
        settle()
        return true
    }

    /// `{players: {<id>: {playing, positionMs, …}}}`.
    var state: [String: JSONValue] {
        var players: [String: JSONValue] = [:]
        var speaking: Set<String> = []
        for entry in entries {
            // Rows of a repeat share an id: the one that plays speaks for it, or else the last.
            guard entry.picture.playing || !speaking.contains(entry.id) else { continue }
            if entry.picture.playing { speaking.insert(entry.id) }
            var fields: [String: JSONValue] = [
                "playing": .bool(entry.picture.playing),
                "positionMs": .number(Double(entry.picture.positionMs)),
                "durationMs": .number(Double(entry.picture.durationMs)),
                "buffering": .bool(entry.buffering),
                "status": .string(entry.picture.status),
                "captionTrack": .string(entry.picture.captionTrack),
                "fullscreen": .bool(full === entry),
                "pictureInPicture": .bool(small === entry),
                "rate": .number(entry.rate),
            ]
            if let error = entry.error { fields["error"] = .string(error.rawValue) }
            players[entry.id] = .object(fields)
        }
        return ["players": .object(players)]
    }

    private func find(_ id: String) -> Entry? {
        entries.last { $0.id == id && $0.picture.playing } ?? entries.last { $0.id == id }
    }

    // MARK: Controls and calls

    func toggle(_ slot: PrototypeVideoSlot) {
        guard let entry = entries.first(where: { $0.slot === slot }) else { return }
        if entry.picture.playing { pause(entry) } else { play(entry) }
        settle()
    }

    func seek(_ slot: PrototypeVideoSlot, to positionMs: Int) {
        guard let entry = entries.first(where: { $0.slot === slot }) else { return }
        seek(entry, positionMs)
        settle()
    }

    /// The full-screen button of the node, and of the layer that covers it.
    func toggleFullscreen(_ slot: PrototypeVideoSlot) {
        guard let entry = entries.first(where: { $0.slot === slot }) else { return }
        if full === entry { fill(nil) } else { _ = enterFullscreen(entry) }
        settle()
    }

    /// The picture-in-picture button of the node, and of the layer that covers it.
    func startPictureInPicture(_ slot: PrototypeVideoSlot) {
        guard let entry = entries.first(where: { $0.slot === slot }) else { return }
        _ = enterPictureInPicture(entry)
        settle()
    }

    /// The accessibility escape, while a video fills the window. False when none does.
    func exitFullscreen() -> Bool {
        guard full != nil else { return false }
        fill(nil)
        settle()
        return true
    }

    /// The next caption track that can be read, then off, then the first again.
    func nextCaptions(_ slot: PrototypeVideoSlot) {
        guard let entry = entries.first(where: { $0.slot === slot }) else { return }
        let ids = entry.captions.compactMap(Self.trackId)
        let now = ids.firstIndex { $0.utf16.elementsEqual(entry.picture.captionTrack.utf16) }
        let next = ids[(now.map { $0 + 1 } ?? 0)...]
        if !next.contains(where: { choose(entry, $0) == nil }) { _ = choose(entry, "") }
        settle()
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        guard let id = call.args["player"]?.stringValue else { return Self.missing("player") }
        guard let entry = find(id) else { return .failure(.invalidArgs, "unknown_player: \(id)") }
        let result = perform(entry, call.call, call.args)
        settle()
        return result
    }

    private func perform(_ entry: Entry, _ call: String, _ args: [String: JSONValue]) -> PlatformCallResult {
        switch call {
        case "media.play": play(entry)
        case "media.pause": pause(entry)
        case "media.toggle": if entry.picture.playing { pause(entry) } else { play(entry) }
        case "media.stop":
            pause(entry)
            seek(entry, 0)
        case "media.seek":
            guard let position = Self.integer(args["positionMs"]) else { return Self.missing("positionMs") }
            seek(entry, position)
        case "media.seekBy":
            guard let delta = Self.integer(args["deltaMs"]) else { return Self.missing("deltaMs") }
            seek(entry, entry.picture.positionMs + delta)
        default: return set(entry, call, args)
        }
        // A player that can't play says why, so the call's onError runs instead of nothing happening.
        guard let code = entry.error else { return .success(.object([:])) }
        return .failure(.unavailable, "\(code.rawValue): \(entry.picture.note ?? "")")
    }

    private func set(_ entry: Entry, _ call: String, _ args: [String: JSONValue]) -> PlatformCallResult {
        switch call {
        case "media.setRate":
            guard let rate = args["rate"]?.numberValue else { return Self.missing("rate") }
            entry.rate = rate
            entry.player?.setRate(rate)
        case "media.setVolume":
            guard let volume = args["volume"]?.numberValue else { return Self.missing("volume") }
            entry.volume = volume
        case "media.setMuted":
            guard case let .bool(muted)? = args["muted"] else { return Self.missing("muted") }
            entry.muted = muted
        case "media.setLoop":
            guard case let .bool(loop)? = args["loop"] else { return Self.missing("loop") }
            setLoop(entry, loop)
        case "media.setCaptions":
            guard let track = args["track"]?.stringValue else { return Self.missing("track") }
            if let refusal = choose(entry, track) { return refusal }
        case "media.enterFullscreen":
            if let refusal = enterFullscreen(entry) { return refusal }
        case "media.exitFullscreen":
            if full === entry { fill(nil) }
        case "media.enterPictureInPicture":
            if let refusal = enterPictureInPicture(entry) { return refusal }
        default: return .failure(.unsupported, "\(call) isn't supported here yet")
        }
        entry.player?.setVolume(entry.loudness)
        return .success(.object([:]))
    }

    /// `media.ended {player}` and `media.error {player, code}` put the player in that state and free its
    /// decoder. The runtime delivers the event itself, so nothing is emitted. A status can't be
    /// simulated: it is the real player's.
    func simulate(_ event: PlatformEvent) -> Bool {
        guard let fields = event.data.objectFields, let entry = fields["player"]?.stringValue.flatMap(find)
        else { return false }
        switch event.event {
        case "media.ended":
            drop(entry)
            entry.picture.status = "ended"
            if entry.picture.durationMs >= 0 { entry.picture.positionMs = entry.picture.durationMs }
        case "media.error":
            guard let code = fields["code"]?.stringValue.flatMap(PrototypeMediaError.init(rawValue:))
            else { return false }
            drop(entry)
            if full === entry { fill(nil) }
            entry.picture.status = "error"
            entry.picture.note = "simulated"
            entry.error = code
        default: return false
        }
        entry.reported = (entry.picture.status, entry.picture.playing)
        publish()
        return true
    }

    /// Off screen nothing plays but the small window, which being back closes; what did play goes on then.
    func setForeground(_ foreground: Bool) {
        guard self.foreground != foreground else { return }
        self.foreground = foreground
        if foreground {
            entries.filter(\.interrupted).forEach(play)
            shrink(nil)
        } else {
            let next = leaving()
            for entry in entries where entry.picture.playing && small !== entry && !entry.casting {
                // The system opens the window for a playing one only, and pauses it itself when it opens none.
                if entry !== next { pause(entry) }
                entry.interrupted = true
            }
        }
        settle()
    }

    private static func integer(_ value: JSONValue?) -> Int? {
        guard case let .number(number)? = value else { return nil }
        return Int(exactly: number.rounded(.towardZero))
    }

    private static func missing(_ argument: String) -> PlatformCallResult {
        .failure(.invalidArgs, "media calls require \(argument)")
    }
}
