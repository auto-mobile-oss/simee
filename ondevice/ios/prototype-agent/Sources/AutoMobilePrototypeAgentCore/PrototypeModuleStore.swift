/// What a built-in fake keeps for each prototype (#4094), one text per prototype id. The text may carry
/// a token, so an implementation must never put it in an error.
protocol PrototypeModuleStore {
    func load(id: String) throws -> String?
    func save(id: String, text: String) throws
    /// Whether there was a text to delete.
    func delete(id: String) throws -> Bool
}

/// `module`'s texts in the store that `storage.secure` uses, under a service of their own. In the Keychain
/// that is `dev.automobile.prototype.<module>#<id>`, in the app the agent runs in, and like any Keychain
/// item it can outlive the app; `clear_prototype_storage` deletes it.
struct SecurePrototypeModuleStore: PrototypeModuleStore {
    let module: String
    let values: any PrototypeSecureValueStore

    private var key: String { "#\(module)" }
    private func entry(_ id: String) -> String { "\(module)#\(id)" }

    func load(id: String) throws -> String? {
        try values.readAll(id: entry(id)).entries[key]?.value
    }

    func save(id: String, text: String) throws {
        try values.write(id: entry(id), key: key, entry: PrototypeSecureEntry(version: 1, value: text))
    }

    func delete(id: String) throws -> Bool { try values.deleteAll(id: entry(id)) > 0 }
}

/// How the user answers one of the runtime's own sheets, once; `cancelled` when they or the call's task
/// cancel.
@MainActor
final class PrototypeSheetAnswer<Value: Sendable> {
    private let cancelled: Value
    private var waiting: CheckedContinuation<Value, Never>?
    private var given: Value?
    /// Answered or cancelled, even while the call that asked has yet to run on.
    private(set) var isGiven = false

    init(cancelled: Value) { self.cancelled = cancelled }

    func cancel() { give(cancelled) }

    func give(_ value: Value) {
        guard !isGiven else { return }
        isGiven = true
        given = value
        waiting?.resume(returning: value)
        waiting = nil
    }

    func value() async -> Value {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                if isGiven { continuation.resume(returning: given ?? cancelled) }
                else { waiting = continuation }
            }
        } onCancel: {
            Task { @MainActor in self.cancel() }
        }
    }
}

/// A module that takes effect only once the session can also write the call's result.
@MainActor
protocol PrototypeStagedCallModule: PrototypePlatformModule {
    /// Turns what the host queued for `call` into this module's own answer.
    func outcome(_ call: PlatformCall, _ outcome: PlatformCallResult) -> PlatformCallResult
    /// Applies the change behind a success; a failure means nothing changed.
    func commit(_ callId: String) -> PlatformCallResult?
    func discard(_ callId: String)
}
