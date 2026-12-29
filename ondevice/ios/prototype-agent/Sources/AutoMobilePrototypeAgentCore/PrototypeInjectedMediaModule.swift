import Foundation

/// A module whose queued results are the host's stand-in for something it must look up: a queued result
/// is checked as it is queued, and turned into the call's result as the call takes it.
@MainActor
protocol PrototypeScriptedResultModule {
    /// Why `result` can't answer `call`, before any call asks.
    func refusal(call: String, result: JSONValue) -> String?
    func scripted(_ call: PlatformCall, result: JSONValue) -> PlatformCallResult
}

/// `mediaLibrary` and `camera` as a host answers them (#4055), the twin of Kotlin's
/// `PrototypeInjectedMediaModule`. Nothing here opens a picker or a camera: a queued result names items
/// the host put on the device. A call with nothing queued is `unavailable` until the system's own picker
/// and camera are wired up (#4076).
///
/// Only the injected agent registers these, never the viewers.
@MainActor
final class PrototypeInjectedMediaModule: PrototypePlatformModule, PrototypeScriptedResultModule {
    private static let pick = "mediaLibrary.pick"

    static func all(_ media: PrototypeDeviceMedia) -> [any PrototypePlatformModule] {
        [
            PrototypeInjectedMediaModule(
                "mediaLibrary", answers: pick, media,
                also: [PrototypeMediaItems.capability] + PrototypeMediaItemRequest.types
            ),
            PrototypeInjectedMediaModule(
                "camera", answers: "camera.capture", media, also: ["prototype_platform_camera_capture_v1"]
            ),
        ]
    }

    let name: String
    /// What the module adds to an agent beside its own `capability`.
    let otherCapabilities: [String]
    let supportsSimulation = true
    let state: [String: JSONValue] = [:]
    let events: AsyncStream<PlatformEvent>
    private let answered: String
    private let media: PrototypeDeviceMedia

    var capability: String { "prototype_platform_\(name)_v1" }

    private init(_ name: String, answers: String, _ media: PrototypeDeviceMedia, also: [String]) {
        self.name = name
        self.media = media
        answered = answers
        otherCapabilities = also
        events = AsyncStream { $0.finish() }
    }

    func availability() -> PlatformAvailability { .ready }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        .failure(.unavailable, call.call == answered
            ? "\(answered) has no answer queued: a host gives it one with simulate"
            : "\(call.call) needs a live camera, which this runtime doesn't have")
    }

    func refusal(call: String, result: JSONValue) -> String? {
        guard call == answered else { return "\(call) can't be answered with media" }
        guard let ids = Self.ids(result) else { return "A \(call) result is {media: [device media item ids]}" }
        let most = call == Self.pick ? 64 : 1
        guard (1 ... most).contains(ids.count) else { return "A \(call) result names 1 to \(most) media items" }
        guard ids.allSatisfy({ media.lookup($0) != nil }) else {
            return "A \(call) result names a media item that isn't here"
        }
        return nil
    }

    func scripted(_ call: PlatformCall, result: JSONValue) -> PlatformCallResult {
        let ids = Self.ids(result) ?? []
        let items = ids.compactMap(media.lookup)
        // A pick without maxItems takes one, and gets the item itself rather than a list of one.
        let most = call.args["maxItems"]?.numberValue.map { Int($0) } ?? 1
        let asked = call.args["media"]?.stringValue ?? ""
        if items.isEmpty || items.count < ids.count {
            return .failure(.platformError, "The media item queued for \(call.call) is gone")
        }
        if items.count > most {
            return .failure(
                .platformError,
                "The host answered with \(items.count) files, and this \(call.call) takes at most \(most)"
            )
        }
        guard items.allSatisfy({ Self.matches(asked, $0.kind) }) else {
            return .failure(.platformError, "The host answered with a file that isn't \(asked)")
        }
        return .success(most == 1 ? items[0].json : .array(items.map(\.json)))
    }

    private static func matches(_ asked: String, _ kind: String) -> Bool {
        switch asked {
        case "image", "images": kind == "image"
        case "video", "videos": kind == "video"
        default: kind != "audio"
        }
    }

    /// The items a queued `{media: [ids]}` names; nil when `result` is anything else.
    static func ids(_ result: JSONValue) -> [String]? {
        guard let fields = result.objectFields, fields.count == 1, case let .array(values)? = fields["media"]
        else { return nil }
        let ids = values.compactMap(\.stringValue).filter(PrototypeMediaItems.isMediaId)
        return ids.count == values.count ? ids : nil
    }
}
