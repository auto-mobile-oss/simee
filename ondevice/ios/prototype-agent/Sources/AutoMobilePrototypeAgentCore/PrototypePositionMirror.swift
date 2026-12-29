/// Keeps a `videoPlayer`'s `positionKey` and its player in step (#4078), the twin of Kotlin's
/// `PrototypePositionMirror`. The player's position is written to the key; a value someone else wrote,
/// such as a slider bound to the key, holds those writes until it rests, and then the player seeks to it.
struct PrototypePositionMirror {
    /// How long a value stays still before the player seeks to it: a finger that let go.
    static let restMs = 250

    /// The key's value as last agreed on.
    private var agreed: Double
    /// A position written that the state doesn't show yet.
    private var written: Double?
    private var held = false

    init(_ initial: Double) { agreed = initial }

    /// The key now reads `value`. True when another writer put it there: seek once it rests.
    mutating func changed(_ value: Double) -> Bool {
        if value == written {
            written = nil
            agreed = value
            return false
        }
        if value == agreed, !held { return false }
        written = nil
        held = true
        return true
    }

    /// The player was sent to `value`, which had rested.
    mutating func rested(_ value: Double) {
        agreed = value
        held = false
    }

    /// What to write for a player at `positionMs`, or nil for nothing.
    mutating func write(_ positionMs: Int) -> Double? {
        let position = Double(positionMs)
        guard !held, written == nil, position != agreed else { return nil }
        written = position
        return position
    }
}
