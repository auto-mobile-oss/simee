import Foundation

/// Root `auth` block rules (#14303) the contract cannot express, the twin of TypeScript's
/// `prototypeAuth.ts`: the block needs `auth` in `requires.platform`, account ids are unique, and an
/// `auth.*` call needs the block's accounts.
enum PrototypeAuthRules {
    static func validateBlock(_ auth: JSONValue?, requires: JSONValue?) throws {
        guard let block = auth?.objectFields else { return }
        guard PrototypeContractValidator.strings(requires?.objectFields?["platform"]).contains("auth") else {
            throw PrototypeContractValidator.invalid("auth", "The auth block requires auth in requires.platform")
        }
        try validateProvider(block)
        guard case let .array(accounts)? = block["accounts"] else { return }
        var seen: [JSONValue?] = []
        for (index, account) in accounts.enumerated() {
            let id = account.objectFields?["id"]
            if seen.contains(id) {
                throw PrototypeContractValidator.invalid("auth.accounts[\(index)].id", "Duplicate account id")
            }
            seen.append(id)
        }
    }

    private static let oauthRequired = ["authorizationEndpoint", "tokenEndpoint", "clientId", "tokenAudience"]

    /// The fake provider lists accounts and names no server; `oauth` names one and lists no accounts
    /// (#4094). iOS has no real sign-in yet: it validates the block and doesn't advertise it.
    private static func validateProvider(_ block: [String: JSONValue]) throws {
        func fail(_ field: String, _ message: String) -> any Error {
            PrototypeContractValidator.invalid("auth.\(field)", message)
        }
        if block["provider"] == .string("oauth") {
            if block["accounts"] != nil { throw fail("accounts", "The oauth provider lists no accounts") }
            if let missing = oauthRequired.first(where: { block[$0] == nil }) {
                throw fail(missing, "The oauth provider needs \(missing)")
            }
            return
        }
        if block["accounts"] == nil { throw fail("accounts", "The fake provider needs accounts") }
        if let extra = (oauthRequired + ["scopes"]).first(where: { block[$0] != nil }) {
            throw fail(extra, "\(extra) is only for the oauth provider")
        }
    }

    static func validateCall(_ call: String, path: String, hasAuth: Bool) throws {
        guard call.hasPrefix("auth."), !hasAuth else { return }
        throw PrototypeContractValidator.invalid("\(path).call", "\(call) requires a root auth block")
    }
}
