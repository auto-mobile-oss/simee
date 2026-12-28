import Foundation

/// The device's microphone, as a voice note needs it.
@MainActor
protocol PrototypeVoiceRecorder: AnyObject {
    /// Whether the app may record. Shows the system's dialog when it was never asked.
    func authorize() async -> Bool
    /// Opens the microphone and records into `file` until `finish` or `close`. `ended` says that the
    /// system stopped it, and whether what was recorded so far can be kept.
    func start(_ file: URL, ended: @escaping @MainActor (_ usable: Bool) -> Void) throws
    /// The loudest sample since the last call, 0 to 1.
    func level() -> Double
    /// Completes the file; false when there is no sound in it to keep.
    func finish() -> Bool
    /// Closes the microphone, whether or not the file was finished. Safe to call again.
    func close()
}

/// `audioRecorder`: a voice note (#4055), the twin of Kotlin's `PrototypeAudioRecorderModule`. `start`
/// opens the microphone, `stop` answers with the recording as a device media item and `cancel` throws
/// it away. The microphone is open only while `status` is `recording`.
///
/// A recording goes with its show: a dismissal, another show, or a patch that leaves no `stop` to
/// collect it deletes it. In the background, or at the time limit, recording ends and what there is
/// waits for `stop`.
///
/// Only the injected agent registers this, and only in an app that can record, never the viewers.
@MainActor
final class PrototypeAudioRecorderModule: PrototypePlatformModule, PrototypeScriptedResultModule {
    /// The contract's largest `maxDurationMs`, and how long a recording is without one.
    nonisolated static let maxDurationMs = 300_000
    nonisolated static let meterMs = 100
    nonisolated static let mimeType = "audio/mp4"
    private static let stopCall = "audioRecorder.stop"

    /// `Library/Caches/automobile-prototype-recordings` in the app's container.
    static var appDirectory: URL {
        URL.cachesDirectory.appendingPathComponent("automobile-prototype-recordings", isDirectory: true)
    }

    private struct Take {
        let id: Int
        let file: URL
        let startedMs: Int
        let maxMs: Int
        /// How long it is, once it has ended.
        var lengthMs: Int?
    }

    private enum Status: String { case recording, stopped, permissionDenied = "permission_denied", error }

    let name = "audioRecorder"
    let capability = PrototypeMediaCaptureAvailability.microphoneCapability
    let supportsSimulation = true

    private let recorder: any PrototypeVoiceRecorder
    private let media: PrototypeDeviceMedia
    private let directory: URL
    private let nowMs: () -> Int
    private let wait: @Sendable (Int) async -> Void
    private var take: Take?
    private var takes = 0
    /// Counts the shows, so nothing a call was waiting for lands in a later one.
    private var show = 0
    private var starting = false
    private var background = false
    private var meter: Task<Void, Never>?
    private var status = Status.stopped
    private var level = 0.0
    private var elapsedMs = 0
    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0

    init(
        recorder: any PrototypeVoiceRecorder,
        media: PrototypeDeviceMedia,
        directory: URL,
        nowMs: @escaping () -> Int = { Int(ProcessInfo.processInfo.systemUptime * 1000) },
        wait: @escaping @Sendable (Int) async -> Void = {
            try? await Task.sleep(nanoseconds: UInt64($0) * 1_000_000)
        }
    ) {
        self.recorder = recorder
        self.media = media
        self.directory = directory
        self.nowMs = nowMs
        self.wait = wait
    }

    func forPresentation() -> PrototypeAudioRecorderModule {
        PrototypeAudioRecorderModule(recorder: recorder, media: media, directory: directory, nowMs: nowMs, wait: wait)
    }

    func availability() -> PlatformAvailability { .ready }

    var state: [String: JSONValue] {
        [
            "status": .string(status.rawValue), "level": .number(level), "elapsedMs": .number(Double(elapsedMs)),
        ]
    }

    var events: AsyncStream<PlatformEvent> {
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(64)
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
        switch call.call {
        case "audioRecorder.start":
            return await start(maxMs: call.args["maxDurationMs"]?.numberValue.map { Int($0) } ?? Self.maxDurationMs)
        case Self.stopCall: return await collect()
        case "audioRecorder.cancel":
            discard(.stopped)
            return .success(.object([:]))
        default: return .failure(.unsupported, "Unknown call \(call.call)")
        }
    }

    private func start(maxMs: Int) async -> PlatformCallResult {
        guard !starting, take == nil || take?.lengthMs != nil else {
            return .failure(.tooManyInFlight, "A recording is already running")
        }
        let shown = show
        starting = true
        let allowed = await recorder.authorize()
        starting = false
        // The prompt can outlive the prototype.
        guard shown == show, !Task.isCancelled else { return .failure(.cancelled, "Prototype closed") }
        guard allowed else {
            discard(.permissionDenied)
            return .failure(.permissionDenied, "Microphone permission denied: allow it in Settings")
        }
        guard !background else { return .failure(.unavailable, "The app is in the background") }
        // One that ran into its limit and was never collected.
        discard(.stopped)
        takes += 1
        let id = takes
        let file = directory.appendingPathComponent("note-\(UUID().uuidString).m4a")
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try recorder.start(file) { [weak self] usable in self?.ended(id, usable: usable) }
        } catch {
            recorder.close()
            try? FileManager.default.removeItem(at: file)
            report(.error)
            return .failure(.platformError, "The microphone could not be opened: \(error.localizedDescription)")
        }
        take = Take(id: id, file: file, startedMs: nowMs(), maxMs: maxMs)
        report(.recording)
        meter = Task { [weak self, wait] in
            var next: Int? = min(Self.meterMs, maxMs)
            while let ms = next, !Task.isCancelled {
                await wait(ms)
                next = self?.tick(id)
            }
        }
        return .success(.object([:]))
    }

    /// Reads the level of take `id`; how long to wait for the next reading, or nil when it has ended.
    private func tick(_ id: Int) -> Int? {
        guard let take, take.id == id, take.lengthMs == nil else { return nil }
        let elapsed = length(take)
        guard elapsed < take.maxMs else {
            end()
            return nil
        }
        report(.recording, level: min(max(recorder.level(), 0), 1), elapsedMs: elapsed)
        return min(Self.meterMs, take.maxMs - elapsed)
    }

    private func collect() async -> PlatformCallResult {
        guard take != nil else {
            report(.stopped)
            return .failure(.unavailable, "There is no recording to stop")
        }
        if take?.lengthMs == nil { end() }
        guard let ended = take, let length = ended.lengthMs else {
            return .failure(.platformError, "Nothing was recorded")
        }
        take = nil
        defer { try? FileManager.default.removeItem(at: ended.file) }
        let shown = show
        var facts = await PrototypeMediaProbe.read(ended.file, mimeType: Self.mimeType) ?? PrototypeMediaFacts()
        guard shown == show else { return .failure(.cancelled, "Prototype closed") }
        if facts.durationMs == nil { facts.durationMs = length }
        do {
            let size = try FileManager.default.attributesOfItem(atPath: ended.file.path)[.size] as? Int ?? 0
            let item = try media.add(
                ended.file, mimeType: Self.mimeType, byteCount: size, name: nil, facts: facts, source: .microphone
            )
            return .success(item.json)
        } catch {
            if take == nil { report(.error) }
            return .failure(
                .platformError, (error as? PrototypeMediaItemRefusal)?.message ?? "Cannot store the recording"
            )
        }
    }

    /// Ends the running take with its file kept for `stop`, or drops it when there is nothing in it.
    private func end() {
        guard let take, take.lengthMs == nil else { return }
        let length = self.length(take)
        guard recorder.finish() else { return discard(.error) }
        closeMicrophone()
        self.take?.lengthMs = length
        report(.stopped, elapsedMs: length)
    }

    private func ended(_ id: Int, usable: Bool) {
        guard let take, take.id == id, take.lengthMs == nil else { return }
        if usable { end() } else { discard(.error) }
    }

    private func length(_ take: Take) -> Int { min(max(nowMs() - take.startedMs, 0), take.maxMs) }

    private func closeMicrophone() {
        meter?.cancel()
        meter = nil
        recorder.close()
    }

    private func discard(_ status: Status) {
        if let take {
            if take.lengthMs == nil { closeMicrophone() }
            try? FileManager.default.removeItem(at: take.file)
        }
        take = nil
        report(status)
    }

    /// The show ended or another begins: nothing recorded in it is left, and nothing is reported.
    func endShow() {
        show += 1
        let listeners = subscribers
        subscribers = [:]
        discard(.stopped)
        subscribers = listeners
        try? FileManager.default.removeItem(at: directory)
    }

    /// A patch changed the shown spec.
    func patched(_ spec: PrototypeSpec) {
        guard take != nil else { return }
        let places = [spec.authoredRoot, .object(spec.platformHandlers), .array(spec.links), spec.channels ?? .null]
        if !places.contains(where: { Self.stops($0) }) { discard(.stopped) }
    }

    /// Without the audio background mode the system suspends a recording, so it ends here instead.
    func inBackground(_ background: Bool) {
        self.background = background
        if background { end() }
    }

    private static func stops(_ value: JSONValue) -> Bool {
        switch value {
        case let .object(fields): fields["call"] == .string(stopCall) || fields.values.contains { stops($0) }
        case let .array(values): values.contains { stops($0) }
        default: false
        }
    }

    func refusal(call: String, result: JSONValue) -> String? {
        guard call == Self.stopCall else { return result == .object([:]) ? nil : "A \(call) result is {}" }
        guard let ids = PrototypeInjectedMediaModule.ids(result) else {
            return "A \(call) result is {media: [a media item id]}"
        }
        guard ids.count == 1 else { return "A \(call) result names 1 media item" }
        guard let item = media.lookup(ids[0]) else { return "A \(call) result names a media item that isn't here" }
        return item.kind == "audio" ? nil : "A \(call) result is an audio file"
    }

    /// The host's answer stands in for the microphone, so a real recording ends here.
    func scripted(_ call: PlatformCall, result: JSONValue) -> PlatformCallResult {
        discard(call.call == "audioRecorder.start" ? .recording : .stopped)
        guard call.call == Self.stopCall else { return .success(.object([:])) }
        guard let item = PrototypeInjectedMediaModule.ids(result)?.first.flatMap(media.lookup) else {
            return .failure(.platformError, "The media item queued for \(call.call) is gone")
        }
        report(.stopped, elapsedMs: min(max(item.facts.durationMs ?? 0, 0), Self.maxDurationMs))
        return .success(item.json)
    }

    func stop() {
        endShow()
        subscribers.values.forEach { $0.finish() }
        subscribers = [:]
    }

    private func report(_ status: Status, level: Double = 0, elapsedMs: Int = 0) {
        let changed = status != self.status
        self.status = status
        self.level = level
        self.elapsedMs = elapsedMs
        let event: PlatformEvent = changed
            ? PlatformEvent(event: "audioRecorder.statusChanged", data: .object(["status": .string(status.rawValue)]))
            : .stateRefresh(name)
        subscribers.values.forEach { $0.yield(event) }
    }
}
