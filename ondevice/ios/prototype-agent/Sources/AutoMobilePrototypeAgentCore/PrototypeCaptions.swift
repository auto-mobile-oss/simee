import Foundation

/// A `videoPlayer`'s captions (#4078): the cues of an uploaded WebVTT file or of a `/data` array, and
/// what shows at a position. The twin of Kotlin's `PrototypeCaptions`; both replay
/// `test/fixtures/prototype-captions`. Tags are dropped and cue settings ignored: every cue is plain
/// text at the bottom.
enum PrototypeCaptions {
    struct Cue: Equatable, Sendable {
        let startMs: Int
        let endMs: Int
        let text: String
    }

    private static let entities = [
        ("&lt;", "<"), ("&gt;", ">"), ("&nbsp;", "\u{a0}"), ("&lrm;", "\u{200e}"), ("&rlm;", "\u{200f}"),
        // Last, so that `&amp;lt;` stays `&lt;`.
        ("&amp;", "&"),
    ]

    /// The cues of a WebVTT file, or nil when `text` isn't one. A cue that can't be read is left out.
    static func webVtt(_ text: String) -> [Cue]? {
        // By scalar: Swift reads `\r\n` as one character, and a mark after a line end joins it.
        var scalars = Array(text.unicodeScalars)
        if scalars.first == "\u{feff}" { scalars.removeFirst() }
        var lines = [String.UnicodeScalarView()]
        for (index, scalar) in scalars.enumerated() {
            if scalar == "\n", index > 0, scalars[index - 1] == "\r" { continue }
            if scalar == "\n" || scalar == "\r" { lines.append(.init()) }
            else { lines[lines.count - 1].append(scalar) }
        }
        let header = String(lines[0])
        guard header == "WEBVTT" || header.hasPrefix("WEBVTT ") || header.hasPrefix("WEBVTT\t") else { return nil }
        var cues: [Cue] = []
        var block: [String] = []
        // The header is a block too; it has no timing, so it gives no cue.
        for line in lines.map(String.init) + [""] {
            if !line.isEmpty { block.append(line) }
            else {
                if let cue = cue(block) { cues.append(cue) }
                block = []
            }
        }
        return cues
    }

    private static func cue(_ block: [String]) -> Cue? {
        guard let at = block.prefix(2).firstIndex(where: { $0.contains("-->") }),
              let times = block[at].wholeMatch(
                  of: #/[ \t]*([0-9:.]+)[ \t]+-->[ \t]+([0-9:.]+)(?:[ \t].*)?/#
              ),
              let start = ms(times.1), let end = ms(times.2) else { return nil }
        return valid(start, end, plain(block[(at + 1)...].joined(separator: "\n")))
    }

    private static func ms(_ time: Substring) -> Int? {
        guard let parts = time.wholeMatch(of: #/(?:([0-9]{2,3}):)?([0-5][0-9]):([0-5][0-9])\.([0-9]{3})/#),
              let minutes = Int(parts.2), let seconds = Int(parts.3), let millis = Int(parts.4)
        else { return nil }
        let hours = parts.1.flatMap { Int($0) } ?? 0
        return ((hours * 60 + minutes) * 60 + seconds) * 1000 + millis
    }

    private static func plain(_ text: String) -> String {
        entities.reduce(text.replacing(#/<[^>]*>/#, with: "")) {
            $0.replacingOccurrences(of: $1.0, with: $1.1)
        }
    }

    private static func valid(_ startMs: Int, _ endMs: Int, _ text: String) -> Cue? {
        guard endMs > startMs, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
        return Cue(startMs: startMs, endMs: endMs, text: text)
    }

    /// The cues of a `/data` array of `{startMs, endMs, text}`, or nil when `value` is no array.
    static func cues(_ value: JSONValue?) -> [Cue]? {
        guard case let .array(items)? = value else { return nil }
        return items.compactMap { item in
            guard let fields = item.objectFields, let text = fields["text"]?.stringValue,
                  let start = fields["startMs"]?.numberValue.flatMap({ Int(exactly: $0.rounded(.towardZero)) }),
                  let end = fields["endMs"]?.numberValue.flatMap({ Int(exactly: $0.rounded(.towardZero)) })
            else { return nil }
            return valid(start, end, text)
        }
    }

    /// What shows at `positionMs`: every cue under way, a line or more each, or nil.
    static func shown(_ cues: [Cue], at positionMs: Int) -> String? {
        let text = cues.filter { positionMs >= $0.startMs && positionMs < $0.endMs }.map(\.text)
        return text.isEmpty ? nil : text.joined(separator: "\n")
    }
}
