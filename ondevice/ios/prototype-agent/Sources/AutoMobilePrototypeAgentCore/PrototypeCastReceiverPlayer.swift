import Foundation

/// The player on the simulated cast receiver (#4091): a clock that plays, pauses and seeks. It has no
/// picture, holds no decoder and fetches nothing.
@MainActor
final class PrototypeCastReceiverPlayer: PrototypeVideoPlayer {
    private let length: Int
    private let now: () -> Int
    private var anchorMs = 0
    private var since = 0
    private var rate = 1.0
    private var loop = false
    private(set) var playing = false

    init(length: Int, now: @escaping () -> Int) {
        self.length = length
        self.now = now
    }

    private var raw: Int { anchorMs + (playing ? Int(Double(now() - since) * rate) : 0) }

    var positionMs: Int {
        guard length > 0 else { return raw }
        return loop && playing ? raw % length : min(raw, length)
    }

    var phase: PrototypeVideoPhase { !loop && length > 0 && raw >= length ? .ended : .ready }
    var buffering: Bool { false }
    var durationMs: Int { length > 0 ? length : -1 }
    var aspect: Double? { nil }

    func load(_: PrototypeMediaFile, startMs: Int) { seek(startMs) }
    func play() { change { playing = true } }
    func pause() { change { playing = false } }
    func seek(_ positionMs: Int) {
        anchorMs = positionMs
        since = now()
    }

    func setRate(_ rate: Double) { change { self.rate = rate } }
    func setVolume(_: Double) {}
    func setLoop(_ loop: Bool) { change { self.loop = loop } }
    func show(_: AnyObject?) {}
    func startPictureInPicture() -> Bool { false }
    func stopPictureInPicture() {}
    func followPictureInPicture(_: Bool) {}
    func close() { change { playing = false } }

    /// Keeps the position across a change of how it moves.
    private func change(_ apply: () -> Void) {
        seek(positionMs)
        apply()
    }
}
