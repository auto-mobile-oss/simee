import Foundation

/// Downloads media from a URL for a player, Kotlin's `PrototypeRemoteMedia`. A host without one
/// plays no URL.
@MainActor
protocol PrototypeRemoteMediaFetching: AnyObject {
    /// The whole file. Throws `PrototypeRemoteMediaFailure`, or `CancellationError`.
    func fetch(_ url: String) async throws -> PrototypeMediaFile
}

/// The note says why in words, and never the URL.
struct PrototypeRemoteMediaFailure: Error, Equatable {
    let code: PrototypeMediaError
    let note: String
}

/// Downloads over the transport of remote images: https only, public addresses only, checked again
/// at every redirect. The files stay in `directory`, which must be this object's alone, while the
/// process lives; a file is named by its URL's hash, never the URL.
@MainActor
final class PrototypeRemoteMediaFiles: PrototypeRemoteMediaFetching {
    private let client: any PrototypeHttpClient
    private let directory: URL
    /// More than the players that can be loaded at once hold, so no file goes from under one.
    private let maxFiles: Int
    /// The files of this process, the one used longest ago first.
    private var files: [(name: String, file: PrototypeMediaFile)] = []
    private var swept = false

    init(client: any PrototypeHttpClient, directory: URL, maxFiles: Int = 8) {
        self.client = client
        self.directory = directory
        self.maxFiles = maxFiles
    }

    func fetch(_ url: String) async throws -> PrototypeMediaFile {
        let name = PrototypeBundle.sha256(Data(url.utf8))
        if let known = kept(name) { return known }
        let request = PrototypeHttpRequest(job: PrototypeRequestJob(
            requestId: "media", prototypeId: "media", via: .device, method: .get,
            url: url, headers: [:], body: nil, timeoutMs: nil
        ), maxResponseBytes: PrototypeMediaFiles.maxBytes, isRemoteImage: true, timeoutMs: 60000)
        let response: PrototypeHttpResponse
        do { response = try await client.perform(request) } catch {
            try Task.checkCancellation()
            throw Self.failure((error as? PrototypeHttpFailure)?.error.code)
        }
        try Task.checkCancellation()
        guard (200 ... 299).contains(response.status) else {
            throw Self.failed("the server answered \(response.status)")
        }
        // Another player may have asked for the same URL meanwhile.
        if let known = kept(name) { return known }
        return try await keep(name, response)
    }

    private func kept(_ name: String) -> PrototypeMediaFile? {
        guard let index = files.firstIndex(where: { $0.name == name }) else { return nil }
        let entry = files.remove(at: index)
        guard FileManager.default.fileExists(atPath: entry.file.url.path) else { return nil }
        files.append(entry)
        return entry.file
    }

    private func keep(_ name: String, _ response: PrototypeHttpResponse) async throws -> PrototypeMediaFile {
        let file = PrototypeMediaFile(url: directory.appendingPathComponent(name), mimeType: Self.mimeType(response))
        // What an earlier process left: a URL may answer with another file today.
        if !swept { try? FileManager.default.removeItem(at: directory) }
        swept = true
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            let (body, target) = (response.body, file.url)
            try await Task.detached { try body.write(to: target, options: .atomic) }.value
        } catch { throw Self.failed("it can't be stored") }
        files.removeAll { $0.name == name }
        files.append((name, file))
        while files.count > maxFiles { try? FileManager.default.removeItem(at: files.removeFirst().file.url) }
        return file
    }

    /// By the bytes first: servers often send a file of any kind as `application/octet-stream`.
    private static func mimeType(_ response: PrototypeHttpResponse) -> String {
        let named = response.headers.first { $0.key.lowercased() == "content-type" }?.value
            .prefix(while: { $0 != ";" }).trimmingCharacters(in: .whitespaces).lowercased() ?? ""
        if named.hasPrefix("video/") || named.hasPrefix("audio/") { return named }
        return ["video/mp4", "video/webm", "audio/ogg", "audio/mpeg"]
            .first { PrototypeMediaFiles.matches($0, response.body) } ?? "video/mp4"
    }

    private static func failure(_ code: PrototypeRequestErrorCode?) -> PrototypeRemoteMediaFailure {
        switch code {
        case .blockedDestination, .invalidURL:
            .init(code: .blockedEgress, note: "only an https URL on a public address is played")
        case .tooLarge: failed("it has more than \(PrototypeMediaFiles.maxBytes) bytes")
        case .timeout: failed("it took too long")
        default: failed(code?.rawValue ?? "network")
        }
    }

    private static func failed(_ why: String) -> PrototypeRemoteMediaFailure {
        .init(code: .network, note: "the media can't be downloaded: \(why)")
    }
}

/// A player whose file is still on its way. It takes every call as a loaded one would, stays `loading`
/// meanwhile, and hands what it was told to a player of `engine` once the file is there.
@MainActor
final class PrototypeRemoteVideoPlayer: PrototypeVideoPlayer {
    private let engine: any PrototypeVideoEngine
    private let remote: any PrototypeRemoteMediaFetching
    private var listener: (any PrototypeVideoPlayerListener)?
    private var player: (any PrototypeVideoPlayer)?
    private var download: Task<Void, Never>?
    private var wantsPlay = false
    private var startMs = 0
    private var rate = 1.0
    private var volume = 1.0
    private var loop = false
    private var surface: AnyObject?
    private var smallOnLeave = false

    init(
        engine: any PrototypeVideoEngine, remote: any PrototypeRemoteMediaFetching,
        listener: any PrototypeVideoPlayerListener
    ) {
        self.engine = engine
        self.remote = remote
        self.listener = listener
    }

    var phase: PrototypeVideoPhase { player?.phase ?? .loading }
    var playing: Bool { player?.playing ?? wantsPlay }
    var buffering: Bool { player?.buffering ?? true }
    var positionMs: Int { player?.positionMs ?? startMs }
    var durationMs: Int { player?.durationMs ?? -1 }
    var aspect: Double? { player?.aspect }

    func load(_ file: PrototypeMediaFile, startMs: Int) {
        self.startMs = startMs
        let url = file.url.absoluteString
        download = Task { [weak self, remote] in
            do {
                let file = try await remote.fetch(url)
                self?.start(file)
            } catch let failure as PrototypeRemoteMediaFailure {
                self?.listener?.playerFailed(failure.code, failure.note)
            } catch {}
        }
    }

    private func start(_ file: PrototypeMediaFile) {
        guard let listener else { return }
        if let note = PrototypePlayableMedia.unplayable(file.mimeType) {
            listener.playerFailed(.unsupportedFormat, note)
            return
        }
        let loaded = engine.makePlayer(listener)
        player = loaded
        loaded.setVolume(volume)
        loaded.setRate(rate)
        loaded.setLoop(loop)
        loaded.show(surface)
        loaded.followPictureInPicture(smallOnLeave)
        loaded.load(file, startMs: startMs)
        if wantsPlay { loaded.play() }
        listener.playerChanged()
    }

    func play() {
        wantsPlay = true
        player?.play()
    }

    func pause() {
        wantsPlay = false
        player?.pause()
    }

    func seek(_ positionMs: Int) {
        startMs = positionMs
        player?.seek(positionMs)
    }

    func setRate(_ rate: Double) {
        self.rate = rate
        player?.setRate(rate)
    }

    func setVolume(_ volume: Double) {
        self.volume = volume
        player?.setVolume(volume)
    }

    func setLoop(_ loop: Bool) {
        self.loop = loop
        player?.setLoop(loop)
    }

    func show(_ surface: AnyObject?) {
        self.surface = surface
        player?.show(surface)
    }

    func startPictureInPicture() -> Bool { player?.startPictureInPicture() ?? false }

    func stopPictureInPicture() { player?.stopPictureInPicture() }

    func followPictureInPicture(_ onLeave: Bool) {
        smallOnLeave = onLeave
        player?.followPictureInPicture(onLeave)
    }

    func close() {
        download?.cancel()
        listener = nil
        surface = nil
        player?.close()
    }
}
