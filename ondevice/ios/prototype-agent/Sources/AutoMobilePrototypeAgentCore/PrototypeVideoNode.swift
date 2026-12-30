import Foundation

/// A `videoPlayer` node's own fields (#4078).
struct PrototypeVideoNode: Equatable, Sendable, Decodable {
    enum Autoplay: Equatable, Sendable {
        case off, on, whenVisible
    }

    var player: String?
    var source: JSONValue?
    var poster: String?
    var controls: String?
    var autoplay = Autoplay.off
    var muted: Bool?
    var loop: Bool?
    var startMs = 0
    var positionKey: String?
    var visibleThreshold = PrototypeMediaPool.defaultVisibleThreshold
    var resumePosition = true
    /// The caption tracks: `{id, language, label, source}` each.
    var captions: [JSONValue] = []
    /// Whether the built-in controls have a full-screen button.
    var fullscreen = false
    /// Whether they have a picture-in-picture button, and leaving the app while it plays does the same.
    var pictureInPicture = false

    init() {}

    private enum CodingKeys: String, CodingKey {
        case player, source, poster, controls, autoplay, muted, loop, startMs, positionKey, visibleThreshold,
             resumePosition, captions, fullscreen, pictureInPicture
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        player = try fields.decodeIfPresent(String.self, forKey: .player)
        source = try fields.decodeIfPresent(JSONValue.self, forKey: .source)
        poster = try fields.decodeIfPresent(String.self, forKey: .poster)
        controls = try fields.decodeIfPresent(String.self, forKey: .controls)
        autoplay = switch try fields.decodeIfPresent(JSONValue.self, forKey: .autoplay) {
        case .bool(true)?: .on
        case .string("whenVisible")?: .whenVisible
        default: .off
        }
        muted = try fields.decodeIfPresent(Bool.self, forKey: .muted)
        loop = try fields.decodeIfPresent(Bool.self, forKey: .loop)
        startMs = try fields.decodeIfPresent(Int.self, forKey: .startMs) ?? 0
        positionKey = try fields.decodeIfPresent(String.self, forKey: .positionKey)
        visibleThreshold = try fields.decodeIfPresent(Double.self, forKey: .visibleThreshold)
            ?? PrototypeMediaPool.defaultVisibleThreshold
        resumePosition = try fields.decodeIfPresent(Bool.self, forKey: .resumePosition) ?? true
        captions = try fields.decodeIfPresent([JSONValue].self, forKey: .captions) ?? []
        fullscreen = try fields.decodeIfPresent(Bool.self, forKey: .fullscreen) ?? false
        pictureInPicture = try fields.decodeIfPresent(Bool.self, forKey: .pictureInPicture) ?? false
    }

    /// How much of `frame` the window shows, from 0 to 1.
    static func shownFraction(_ frame: CGRect, in window: CGRect) -> Double {
        let area = frame.width * frame.height
        let shown = frame.intersection(window)
        guard area > 0, !shown.isNull else { return 0 }
        return min(1, Double(shown.width * shown.height / area))
    }

    /// `75000` is `1:15`.
    static func time(_ ms: Int) -> String {
        let seconds = ms / 1000
        return "\(seconds / 60):\(seconds % 60 < 10 ? "0" : "")\(seconds % 60)"
    }
}
