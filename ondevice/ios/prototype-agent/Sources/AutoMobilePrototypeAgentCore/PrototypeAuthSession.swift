import Foundation

/// The fake identity provider's rules (#4094): what a sign-in stores and answers, and what a stored
/// session is worth at launch. The twin of Kotlin's `PrototypeAuthSession`; both replay
/// `test/fixtures/prototype-auth/`.
///
/// The token lives only in `Session.stored`, the text for the Keychain. Nothing else here carries it,
/// and a `Session` never prints it.
enum PrototypeAuthSession {
    static let defaultTTLSeconds = 3600
    /// Where `auth.signIn` writes, and `auth.signOut` removes from, without an `into`.
    static let defaultInto = "/data/session"

    struct Account: Equatable, Sendable {
        let id: String
        let name: String
        let email: String
    }

    /// The root `auth` block of a validated spec.
    struct Provider: Equatable, Sendable {
        let accounts: [Account]
        let ttlMs: Int
        /// A real provider, which iOS can't sign in with yet (#4094).
        let isOAuth: Bool

        init(block: JSONValue) {
            let fields = block.objectFields ?? [:]
            isOAuth = fields["provider"] == .string("oauth")
            if case let .array(listed)? = fields["accounts"] {
                accounts = listed.compactMap { account in
                    guard let account = account.objectFields, let id = account["id"]?.stringValue else { return nil }
                    return Account(
                        id: id, name: account["name"]?.stringValue ?? "", email: account["email"]?.stringValue ?? ""
                    )
                }
            } else { accounts = [] }
            if case let .number(seconds)? = fields["sessionTtlSeconds"] { ttlMs = Int(seconds) * 1000 }
            else { ttlMs = PrototypeAuthSession.defaultTTLSeconds * 1000 }
        }

        func account(_ id: String) -> Account? { accounts.first { $0.id == id } }
    }

    struct Session: Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
        private let token: String
        let userId: String
        let expiresAtMs: Int

        private struct Stored: Codable {
            let token: String
            let userId: String
            let expiresAtMs: Int
        }

        init(token: String, userId: String, expiresAtMs: Int) {
            self.token = token
            self.userId = userId
            self.expiresAtMs = expiresAtMs
        }

        init?(stored: String) {
            // The decoder's error can quote its input, so it stops here.
            guard let fields = try? JSONDecoder().decode(Stored.self, from: Data(stored.utf8)) else { return nil }
            self.init(token: fields.token, userId: fields.userId, expiresAtMs: fields.expiresAtMs)
        }

        /// The text the secure store keeps. It carries the token: never log or report it.
        func stored() -> String {
            let fields = Stored(token: token, userId: userId, expiresAtMs: expiresAtMs)
            // Two strings and an integer always encode.
            return (try? JSONEncoder().encode(fields)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        }

        var description: String { "Session(<redacted>)" }
        var debugDescription: String { description }
        var customMirror: Mirror { Mirror(self, children: [:]) }
    }

    enum SignIn {
        case accepted(Session, result: JSONValue)
        case refused(PlatformErrorCode, String)
    }

    /// A sign-in's result `{userId}`, from the chooser or the host, against the listed accounts.
    static func signIn(_ result: JSONValue?, provider: Provider, tokenId: String, nowMs: Int) -> SignIn {
        guard let userId = result?.objectFields?["userId"]?.stringValue else {
            return .refused(.platformError, "the sign-in result names no userId")
        }
        guard let account = provider.account(userId) else {
            return .refused(.platformError, "no account \(userId)")
        }
        return .accepted(
            Session(token: "fake-\(tokenId)", userId: account.id, expiresAtMs: nowMs + provider.ttlMs),
            result: .object([
                "userId": .string(account.id), "name": .string(account.name), "email": .string(account.email),
            ])
        )
    }

    /// `cancelled` and `unavailable` keep their code; any other is `platform_error`.
    static func failureCode(_ code: PlatformErrorCode) -> PlatformErrorCode {
        code == .cancelled || code == .unavailable ? code : .platformError
    }

    /// `/platform/auth`.
    static func platformState(_ session: Session?) -> [String: JSONValue] {
        guard let session else { return ["signedIn": .bool(false)] }
        return ["signedIn": .bool(true), "userId": .string(session.userId)]
    }

    enum Restored: Equatable {
        case none
        case session(Session)
        /// Past its end: the entry goes, and the spec hears `auth.sessionExpired`.
        case expired
        /// Unreadable, or for an account the spec no longer lists: the entry goes quietly.
        case dropped
    }

    static func restore(_ stored: String?, provider: Provider, nowMs: Int) -> Restored {
        guard let stored else { return .none }
        guard let session = Session(stored: stored) else { return .dropped }
        if session.expiresAtMs <= nowMs { return .expired }
        return provider.account(session.userId) == nil ? .dropped : .session(session)
    }
}
