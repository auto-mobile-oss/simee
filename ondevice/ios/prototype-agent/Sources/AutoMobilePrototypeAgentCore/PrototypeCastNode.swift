/// A `castButton` node's own fields (#4091).
struct PrototypeCastNode: Decodable, Equatable, Sendable {
    let player: String
    let protocols: [String]?
}
