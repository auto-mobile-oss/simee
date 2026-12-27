import Foundation

/// Each prototype's stored sign-in, one text per prototype id. The text carries the session's token,
/// so an implementation must never put it in an error.
protocol PrototypeAuthSessionStore {
    func load(id: String) throws -> String?
    func save(id: String, session: String) throws
    /// Whether there was a session to delete.
    func delete(id: String) throws -> Bool
}

/// The session in the store that `storage.secure` uses, under a service of its own. In the Keychain
/// that is `dev.automobile.prototype.auth#<id>`, in the app the agent runs in, and like any Keychain
/// item it can outlive the app; `clear_prototype_storage` deletes it.
struct SecurePrototypeAuthSessionStore: PrototypeAuthSessionStore {
    let values: any PrototypeSecureValueStore
    private static let key = "#auth"

    private func entry(_ id: String) -> String { "auth#\(id)" }

    func load(id: String) throws -> String? {
        try values.readAll(id: entry(id)).entries[Self.key]?.value
    }

    func save(id: String, session: String) throws {
        try values.write(id: entry(id), key: Self.key, entry: PrototypeSecureEntry(version: 1, value: session))
    }

    func delete(id: String) throws -> Bool { try values.deleteAll(id: entry(id)) > 0 }
}

/// The open account chooser: what it lists, and how the user answers it.
@MainActor
final class PrototypeSignInChooser {
    let accounts: [PrototypeAuthSession.Account]
    private var answer: CheckedContinuation<String?, Never>?
    private var early: String??

    init(accounts: [PrototypeAuthSession.Account]) { self.accounts = accounts }

    func choose(_ accountId: String) { settle(accountId) }
    func cancel() { settle(nil) }

    private func settle(_ value: String?) {
        guard early == nil else { return }
        early = .some(value)
        answer?.resume(returning: value)
        answer = nil
    }

    /// The account the user picks; nil when they or the call's task cancel.
    func chosen() async -> String? {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                if let early { continuation.resume(returning: early) }
                else { answer = continuation }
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

/// The built-in fake identity provider (#4094), one per presentation. `auth.signIn` opens a chooser of
/// the spec's accounts, and the session survives a relaunch in `store` until it ends, the user signs
/// out or the host clears the prototype's storage. No real provider is ever asked, and the token never
/// leaves `store`.
@MainActor
final class PrototypeAuthModule: PrototypeStagedCallModule, PrototypeSimulatedModule {
    nonisolated static let capabilityName = "prototype_platform_auth_v1"
    nonisolated static let signIn = "auth.signIn"
    nonisolated static let signOut = "auth.signOut"
    nonisolated static let expiredEvent = "auth.sessionExpired"
    private static let expiryStepMs = 60000

    let name = "auth"
    let capability = PrototypeAuthModule.capabilityName
    let supportsSimulation = true

    private let store: any PrototypeAuthSessionStore
    private let clock: any PrototypeClock
    private let ids: any PrototypeIdGenerator
    private let log: (String) -> Void

    private enum Change {
        case signIn(PrototypeAuthSession.Session)
        case signOut
    }

    private var specId: String?
    private var provider: PrototypeAuthSession.Provider?
    private var session: PrototypeAuthSession.Session?
    private var expiry: (any PrototypeTimerHandle)?
    private var staged: [String: Change] = [:]
    private var listener: AsyncStream<PlatformEvent>.Continuation?
    /// The session ended before anything listened: the next listener is told.
    private var expiredUnheard = false

    /// The chooser the runtime draws, while `auth.signIn` waits for the user.
    private(set) var chooser: PrototypeSignInChooser? {
        didSet { onChooser?(chooser) }
    }

    var onChooser: ((PrototypeSignInChooser?) -> Void)?

    init(
        store: any PrototypeAuthSessionStore,
        clock: any PrototypeClock = SystemPrototypeClock(),
        ids: any PrototypeIdGenerator = SystemPrototypeIdGenerator(),
        log: @escaping (String) -> Void = { NSLog("[AutoMobilePrototypeAgent] %@", $0) }
    ) {
        self.store = store
        self.clock = clock
        self.ids = ids
        self.log = log
    }

    func forPresentation() -> PrototypeAuthModule {
        PrototypeAuthModule(store: store, clock: clock, ids: ids, log: log)
    }

    var state: [String: JSONValue] { PrototypeAuthSession.platformState(session) }

    var events: AsyncStream<PlatformEvent> {
        listener?.finish()
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(8)
        )
        listener = continuation
        if expiredUnheard {
            expiredUnheard = false
            continuation.yield(PlatformEvent(event: Self.expiredEvent, data: .object([:])))
        }
        return stream
    }

    func availability() -> PlatformAvailability { .ready }

    /// Every show starts from the stored session; without a spec that signs in, nothing is held.
    func configure(for spec: PrototypeSpec?) {
        reset()
        guard let spec, spec.declaredPlatform.contains(name), let block = spec.authBlock else { return }
        let provider = PrototypeAuthSession.Provider(block: block)
        specId = spec.id
        self.provider = provider
        let stored = guarded("read") { try store.load(id: spec.id) } ?? nil
        switch PrototypeAuthSession.restore(stored, provider: provider, nowMs: clock.nowMilliseconds) {
        case .none: break
        case let .session(restored): hold(restored)
        case .dropped: end(spec.id)
        case .expired:
            end(spec.id)
            expiredUnheard = true
        }
    }

    /// Dismissal keeps the stored session; only what this presentation holds ends here.
    private func reset() {
        hold(nil)
        chooser?.cancel()
        chooser = nil
        staged = [:]
        expiredUnheard = false
        specId = nil
        provider = nil
    }

    func stop() {
        expiry?.cancel()
        expiry = nil
        chooser?.cancel()
        chooser = nil
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        switch call.call {
        case Self.signIn: return await choose(call.callId)
        case Self.signOut: return stageSignOut(call.callId)
        default: return .failure(.unsupported, "Unknown auth call \(call.call)")
        }
    }

    func outcome(_ call: PlatformCall, _ outcome: PlatformCallResult) -> PlatformCallResult {
        switch outcome {
        case let .failure(code, message): .failure(PrototypeAuthSession.failureCode(code), message)
        case let .success(value):
            call.call == Self.signOut ? stageSignOut(call.callId) : stageSignIn(call.callId, value)
        }
    }

    /// Asks the user for an account, one sheet at a time, and signs that one in.
    private func choose(_ callId: String) async -> PlatformCallResult {
        guard let provider else { return .failure(.unavailable, "The spec has no auth block") }
        guard chooser == nil else { return .failure(.tooManyInFlight, "A sign-in is already open") }
        let asked = PrototypeSignInChooser(accounts: provider.accounts)
        chooser = asked
        let chosen = await asked.chosen()
        if chooser === asked { chooser = nil }
        guard let chosen else { return .failure(.cancelled, "Sign-in cancelled") }
        return stageSignIn(callId, .object(["userId": .string(chosen)]))
    }

    private func stageSignIn(_ callId: String, _ result: JSONValue) -> PlatformCallResult {
        guard let provider else { return .failure(.unavailable, "The spec has no auth block") }
        switch PrototypeAuthSession.signIn(
            result, provider: provider, tokenId: ids.next(), nowMs: clock.nowMilliseconds
        ) {
        case let .refused(code, message): return .failure(code, message)
        case let .accepted(session, answer):
            staged[callId] = .signIn(session)
            return .success(answer)
        }
    }

    private func stageSignOut(_ callId: String) -> PlatformCallResult {
        staged[callId] = .signOut
        return .success(.object([:]))
    }

    func commit(_ callId: String) -> PlatformCallResult? {
        guard let change = staged.removeValue(forKey: callId), let specId else { return nil }
        do {
            switch change {
            case let .signIn(session):
                try store.save(id: specId, session: session.stored())
                hold(session)
            case .signOut:
                _ = try store.delete(id: specId)
                hold(nil)
            }
            return nil
        } catch {
            // A store may quote what it was given: only the error's type is reported.
            let message = "session store write failed (\(type(of: error)))"
            log(message)
            return .failure(.platformError, message)
        }
    }

    func discard(_ callId: String) { staged[callId] = nil }

    /// The host's `auth.sessionExpired`: the session ends as if its time were up.
    func simulate(_ event: PlatformEvent) -> Bool {
        guard event.event == Self.expiredEvent, session != nil, let specId else { return false }
        end(specId)
        return true
    }

    func refusal(_ event: PlatformEvent) -> String? {
        if event.data.objectFields?.isEmpty != true { return "\(event.event) carries no data" }
        return session == nil ? "nobody is signed in, so no session can expire" : nil
    }

    /// Deletes `id`'s stored session and signs out the prototype showing it; how many were stored.
    func clear(id: String) throws -> Int {
        let deleted = try store.delete(id: id)
        if id == specId { hold(nil) }
        return deleted ? 1 : 0
    }

    /// Signs out and deletes the entry; a refused delete leaves one that has ended for the next launch.
    private func end(_ id: String) {
        _ = guarded("delete") { try store.delete(id: id) }
        hold(nil)
    }

    private func hold(_ next: PrototypeAuthSession.Session?) {
        session = next
        expiry?.cancel()
        expiry = nil
        if next != nil { watch() }
    }

    /// Follows the wall clock in short steps: a timer doesn't count while the device sleeps.
    private func watch() {
        guard let session else { return }
        let left = session.expiresAtMs - clock.nowMilliseconds
        guard left > 0 else {
            if let specId { end(specId) }
            if let listener { listener.yield(PlatformEvent(event: Self.expiredEvent, data: .object([:]))) }
            else { expiredUnheard = true }
            return
        }
        expiry = clock.schedule(afterMilliseconds: min(left, Self.expiryStepMs)) { [weak self] in
            MainActor.assumeIsolated { self?.watch() }
        }
    }

    private func guarded<T>(_ what: String, _ body: () throws -> T) -> T? {
        do { return try body() } catch {
            log("session store \(what) failed (\(type(of: error)))")
            return nil
        }
    }
}

extension PrototypeAuthModule: PrototypePlatformReportModeSource {
    var platformReportMode: PrototypePlatformReport.Mode? { .fake }
}
