import Foundation

/// The `error` values of `/platform/media/players/<id>` (#4078).
enum PrototypeMediaError: String {
    case sourceNotFound = "source_not_found"
    case decode, network
    case unsupportedFormat = "unsupported_format"
    case blockedEgress = "blocked_egress"
}

/// One native player: what a media module needs from a media library, Kotlin's `PrototypeVideoPlayer`.
@MainActor
protocol PrototypeVideoPlayer: AnyObject {
    var phase: PrototypeVideoPhase { get }
    /// Whether it plays, or will as soon as it has loaded enough.
    var playing: Bool { get }
    var buffering: Bool { get }
    var positionMs: Int { get }
    /// -1 while unknown.
    var durationMs: Int { get }
    /// The picture's width over its height, or nil before it is known.
    var aspect: Double? { get }

    /// Loads `file` paused at `startMs`. Called once, before anything else.
    func load(_ file: PrototypeMediaFile, startMs: Int)
    func play()
    func pause()
    func seek(_ positionMs: Int)
    func setRate(_ rate: Double)
    func setVolume(_ volume: Double)
    func setLoop(_ loop: Bool)
    /// Draws into `surface`, a view of the engine's own kind, or nowhere.
    func show(_ surface: AnyObject?)
    /// Asks for the system's small window; false when it can't have one now. The listener hears when it opens.
    func startPictureInPicture() -> Bool
    func stopPictureInPicture()
    /// Whether leaving the app now puts the picture in the small window.
    func followPictureInPicture(_ onLeave: Bool)
    /// Frees the decoder and gives up the surface. Idempotent; the player is unusable afterwards.
    func close()
}

enum PrototypeVideoPhase: String {
    case loading, ready, ended
}

@MainActor
protocol PrototypeVideoPlayerListener: AnyObject {
    /// Anything a player tells of itself may have changed.
    func playerChanged()
    /// Playback reached the end of a source that doesn't loop.
    func playerEnded()
    func playerFailed(_ code: PrototypeMediaError, _ note: String)
    /// The small window opened, or closed: `restoring` when the person went back to the app from it.
    func playerPictureInPicture(_ active: Bool, restoring: Bool)
}

/// A media library behind the `media` module; the one that ships is AVFoundation's `AVPlayer`.
@MainActor
protocol PrototypeVideoEngine {
    /// Whether the host may open the system's small window: an app of its own whose `Info.plist` asks for it.
    var offersPictureInPicture: Bool { get }
    /// Whether this device has such windows too; the iPhone simulator doesn't.
    var hasPictureInPicture: Bool { get }
    /// The player holds `listener` for as long as it lives, until `close`.
    func makePlayer(_ listener: any PrototypeVideoPlayerListener) -> any PrototypeVideoPlayer
}

struct PrototypeMediaFile: Equatable, Sendable {
    let url: URL
    let mimeType: String
}

/// Where this process keeps uploaded media: what `PrototypeMediaUploadReceiver` stored, for players on
/// the main actor.
@MainActor
final class PrototypeMediaLibrary {
    static let shared = PrototypeMediaLibrary()
    private var files: [String: PrototypeMediaFile] = [:]
    /// The files an app made from a prototype carries (#4052). They stay as long as the app runs; an upload
    /// of the same id is played instead.
    private var own: [String: PrototypeMediaFile] = [:]
    /// The device media items (#4055), which players find by their `media:` ids; nil in a viewer.
    weak var items: PrototypeDeviceMedia?

    func find(_ id: String) -> PrototypeMediaFile? {
        PrototypeMediaItems.isMediaId(id) ? items?.playable(id) : files[id] ?? own[id]
    }

    func put(_ id: String, _ file: PrototypeMediaFile?) { files[id] = file }

    func keep(_ id: String, _ file: PrototypeMediaFile) { own[id] = file }

    /// Forgets the uploads.
    func clear() { files = [:] }

    /// The most bytes of a caption file, as an upload may have.
    private static let maxCaptionBytes = 262_144

    /// The text of the caption file `id`; nil without one, or when it is too long to be captions.
    func captions(_ id: String) -> String? {
        guard let url = find(id)?.url, let file = try? FileHandle(forReadingFrom: url) else { return nil }
        defer { try? file.close() }
        guard let bytes = try? file.read(upToCount: Self.maxCaptionBytes + 1), bytes.count <= Self.maxCaptionBytes
        else { return nil }
        return String(bytes: bytes, encoding: .utf8)
    }
}

/// What a contract `mediaSource` names, once resolved: a file or URL to play, or why not.
enum PrototypePlayableMedia: Equatable {
    case playable(PrototypeMediaFile)
    /// The code is the contract's; the note says why in words.
    case refused(PrototypeMediaError, String)

    /// `{asset}` is an uploaded file, and `{data}` a `/data` string that names one or is a URL. Without
    /// `urls` a URL is refused here, before any player sees it: a host that has no transport with an
    /// egress policy plays none.
    @MainActor
    static func resolve(
        _ source: JSONValue?, data: [String: JSONValue]?, urls: Bool, library: PrototypeMediaLibrary
    )
        -> PrototypePlayableMedia
    {
        guard let fields = source?.objectFields else {
            return .refused(.unsupportedFormat, "the player has no source")
        }
        if let id = fields["asset"]?.stringValue { return file(id, library) }
        if let url = fields["url"] { return remote(url.stringValue ?? "", urls) }
        if let sample = fields["sample"]?.stringValue {
            return .refused(.sourceNotFound, "the built-in sample '\(sample)' isn't generated yet")
        }
        guard let path = fields["data"]?.stringValue else {
            return .refused(.sourceNotFound, "the source names nothing")
        }
        let value = PrototypeDataWrite.pointer(ofPath: path)
            .flatMap { PrototypeDataPointer.resolve(data, pointer: $0) }
        if let nested = value?.objectFields, nested["data"] == nil {
            return resolve(value, data: data, urls: urls, library: library)
        }
        guard let named = value?.stringValue else {
            return .refused(.sourceNotFound, "\(path) names no media")
        }
        return named.contains("://") ? remote(named, urls) : file(named, library)
    }

    private static func remote(_ text: String, _ urls: Bool) -> PrototypePlayableMedia {
        guard urls else { return .refused(.blockedEgress, "this app plays no media from a URL") }
        guard let url = URL(string: text), ["http", "https"].contains(url.scheme?.lowercased()) else {
            return .refused(.blockedEgress, "only an https URL is played")
        }
        return .playable(PrototypeMediaFile(url: url, mimeType: ""))
    }

    @MainActor
    private static func file(_ id: String, _ library: PrototypeMediaLibrary) -> PrototypePlayableMedia {
        guard let file = library.find(id) else {
            return .refused(.sourceNotFound, "no uploaded media '\(id)'")
        }
        if let note = unplayable(file.mimeType) { return .refused(.unsupportedFormat, note) }
        return .playable(file)
    }

    /// Why AVFoundation can't open a container, or nil when it can.
    static func unplayable(_ mimeType: String) -> String? {
        let kind = mimeType.split(separator: "/").last.map(String.init) ?? ""
        let name: String
        switch kind {
        case "webm": name = "WebM"
        case "ogg": name = "Ogg"
        default: return nil
        }
        return "iOS can't open \(name) files; upload an MP4 with H.264 or HEVC video and AAC audio"
    }
}
