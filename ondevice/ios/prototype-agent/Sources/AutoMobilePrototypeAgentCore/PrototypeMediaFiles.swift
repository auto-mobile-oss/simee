import Foundation

/// Video, audio and caption files a prototype carries: the types, the limits and the signatures of
/// the live upload contract (`media` in `schemas/prototype-asset-contract.json`).
enum PrototypeMediaFiles {
    static let extensions = [
        "video/mp4": "mp4", "video/webm": "webm", "audio/mp4": "m4a", "audio/mpeg": "mp3",
        "audio/ogg": "ogg", "text/vtt": "vtt",
    ]
    static let maxBytes = 67_108_864
    static let maxCaptionBytes = 262_144
    static let maxCount = 16
    static let maxTotalBytes = 134_217_728

    static func cap(_ type: String) -> Int { type == "text/vtt" ? maxCaptionBytes : maxBytes }

    /// Whether `data` is what `type` says. MP4 and M4A share the `ftyp` box; captions are UTF-8 to the end.
    static func matches(_ type: String, _ data: Data) -> Bool {
        let head = Array(data.prefix(16))
        switch type {
        case "video/mp4", "audio/mp4": return head.dropFirst(4).starts(with: "ftyp".utf8)
        case "video/webm": return head.starts(with: [0x1A, 0x45, 0xDF, 0xA3])
        case "audio/mpeg":
            return head.starts(with: "ID3".utf8) || (head.count >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
        case "audio/ogg": return head.starts(with: "OggS".utf8)
        case "text/vtt": return isCaptions(head) && String(bytes: data, encoding: .utf8) != nil
        default: return false
        }
    }

    /// `WEBVTT` after an optional byte order mark, then white space or the end.
    private static func isCaptions(_ head: [UInt8]) -> Bool {
        let text = head.starts(with: [0xEF, 0xBB, 0xBF]) ? head.dropFirst(3) : head[...]
        guard text.starts(with: "WEBVTT".utf8) else { return false }
        return text.dropFirst(6).first.map { [9, 10, 13, 32].contains($0) } ?? true
    }
}
