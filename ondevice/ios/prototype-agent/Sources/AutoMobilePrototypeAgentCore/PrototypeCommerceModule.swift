import Foundation

/// The open purchase sheet: what it offers, and how the user answers it.
@MainActor
final class PrototypePurchaseOffer {
    let item: PrototypeStoreSession.Item
    fileprivate let answer = PrototypeSheetAnswer(cancelled: false)

    init(item: PrototypeStoreSession.Item) { self.item = item }

    func confirm() { answer.give(true) }
    func cancel() { answer.cancel() }
}

/// The built-in fake store (#4094), one per presentation. `commerce.purchase` opens a sheet for one product
/// of the spec's catalog, and what is bought survives a relaunch in `store` until it ends, the host changes
/// it or clears the prototype's storage. No store is ever asked and no money moves.
@MainActor
final class PrototypeCommerceModule: PrototypeStagedCallModule, PrototypeSimulatedModule {
    nonisolated static let capabilityName = "prototype_platform_commerce_v1"
    nonisolated static let purchase = "commerce.purchase"
    nonisolated static let restore = "commerce.restore"
    nonisolated static let changedEvent = "commerce.entitlementsChanged"
    private static let noCatalog = "The spec has no commerce block"
    private static let expiryStepMs = 60000

    let name = "commerce"
    let capability = PrototypeCommerceModule.capabilityName
    let supportsSimulation = true

    private let store: any PrototypeModuleStore
    private let clock: any PrototypeClock
    private let ids: any PrototypeIdGenerator
    private let log: (String) -> Void

    private struct Purchase {
        let productId: String
        let outcome: PrototypePurchaseOutcome.Outcome
    }

    private var specId: String?
    private var catalog: PrototypeStoreSession.Catalog?
    private var session = PrototypeStoreSession()
    private var expiry: (any PrototypeTimerHandle)?
    private var staged: [String: Purchase] = [:]
    private var simulatedEvent: JSONValue?
    private var listener: AsyncStream<PlatformEvent>.Continuation?
    /// What ended before anything listened: the next listener is told.
    private var unheard: [PlatformEvent] = []

    /// The sheet the runtime draws, while `commerce.purchase` waits for the user.
    private(set) var offer: PrototypePurchaseOffer? {
        didSet { onOffer?(offer) }
    }

    var onOffer: ((PrototypePurchaseOffer?) -> Void)?

    init(
        store: any PrototypeModuleStore,
        clock: any PrototypeClock = SystemPrototypeClock(),
        ids: any PrototypeIdGenerator = SystemPrototypeIdGenerator(),
        log: @escaping (String) -> Void = { NSLog("[AutoMobilePrototypeAgent] %@", $0) }
    ) {
        self.store = store
        self.clock = clock
        self.ids = ids
        self.log = log
    }

    func forPresentation() -> PrototypeCommerceModule {
        PrototypeCommerceModule(store: store, clock: clock, ids: ids, log: log)
    }

    var state: [String: JSONValue] { session.platformState }

    var events: AsyncStream<PlatformEvent> {
        listener?.finish()
        let (stream, continuation) = AsyncStream.makeStream(of: PlatformEvent.self)
        listener = continuation
        unheard.forEach { continuation.yield($0) }
        unheard = []
        return stream
    }

    func availability() -> PlatformAvailability { .ready }

    /// Every show starts from the stored purchases; without a spec that sells something, nothing is held.
    func configure(for spec: PrototypeSpec?) {
        reset()
        guard let spec, spec.declaredPlatform.contains(name), let block = spec.commerceBlock else { return }
        let catalog = PrototypeStoreSession.Catalog(block: block)
        specId = spec.id
        self.catalog = catalog
        if let text = guarded("read", { try store.load(id: spec.id) }) ?? nil { adopt(text, catalog) }
    }

    /// Dismissal keeps the record; only what this presentation holds ends here.
    private func reset() {
        hold(PrototypeStoreSession())
        offer?.cancel()
        offer = nil
        staged = [:]
        simulatedEvent = nil
        unheard = []
        specId = nil
        catalog = nil
    }

    func stop() {
        expiry?.cancel()
        expiry = nil
        offer?.cancel()
        offer = nil
    }

    /// Holds the stored `text`, less what the catalog no longer sells and what has ended.
    private func adopt(_ text: String, _ catalog: PrototypeStoreSession.Catalog) {
        let stored = PrototypeStoreSession.parse(text)
        let listed = (stored ?? PrototypeStoreSession()).listed(in: catalog)
        if listed == stored { hold(listed) } else { keep(listed) }
        endOver(from: session)
    }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        switch call.call {
        case Self.purchase: return await offer(call)
        case Self.restore: return restorePurchases()
        default: return .failure(.unsupported, "Unknown commerce call \(call.call)")
        }
    }

    func outcome(_ call: PlatformCall, _ outcome: PlatformCallResult) -> PlatformCallResult {
        switch outcome {
        case let .failure(code, message):
            call.call == Self.purchase ? stage(call, PrototypeStoreSession.failed(code.rawValue, message))
                : .failure(code == .cancelled ? .cancelled : .platformError, message)
        case let .success(value):
            call.call == Self.purchase ? stage(call, PrototypeStoreSession.outcome(value, newId: newId()))
                : restorePurchases()
        }
    }

    /// Offers the product, one sheet at a time, unless it can't be bought at all.
    private func offer(_ call: PlatformCall) async -> PlatformCallResult {
        guard let catalog else { return .failure(.unavailable, Self.noCatalog) }
        if let refusal = session.refusal(call.productId, catalog) { return .failure(refusal.code, refusal.message) }
        guard let item = catalog.item(call.productId) else { return .failure(.unavailable, Self.noCatalog) }
        // The session cancels a purchase for a new one with the same `into`: its sheet has its answer by
        // now but still stands here, and must not refuse the one that takes its place.
        guard offer?.answer.isGiven ?? true else { return .failure(.tooManyInFlight, "A purchase is already open") }
        let asked = PrototypePurchaseOffer(item: item)
        offer = asked
        let confirmed = await asked.answer.value()
        if offer === asked { offer = nil }
        return stage(call, confirmed ? .result(status: PrototypeStoreSession.purchased, transactionId: newId())
            : PrototypeStoreSession.failed("cancelled", "Purchase cancelled"))
    }

    /// What `outcome` would answer now; `commit` applies it to what is held by then.
    private func stage(_ call: PlatformCall, _ outcome: PrototypePurchaseOutcome.Outcome) -> PlatformCallResult {
        guard let catalog else { return .failure(.unavailable, Self.noCatalog) }
        let step = session.buy(call.productId, catalog, outcome, nowMs: clock.nowMilliseconds)
        if let failure = step.failure { return .failure(failure.code, failure.message) }
        staged[call.callId] = Purchase(productId: call.productId, outcome: outcome)
        return .success(step.result ?? .null)
    }

    func commit(_ callId: String) -> PlatformCallResult? {
        guard let purchase = staged.removeValue(forKey: callId), let specId, let catalog else { return nil }
        let step = session.buy(purchase.productId, catalog, purchase.outcome, nowMs: clock.nowMilliseconds)
        if let failure = step.failure { return .failure(failure.code, failure.message) }
        do { try store.save(id: specId, text: step.session.stored()) } catch {
            // A store may quote what it was given: only the error's type is reported.
            let message = "purchase store write failed (\(type(of: error)))"
            log(message)
            return .failure(.platformError, message)
        }
        hold(step.session)
        if let event = step.event { report(event) }
        return nil
    }

    func discard(_ callId: String) { staged[callId] = nil }

    /// Reads the record again, so purchases a failed read hid at launch come back.
    private func restorePurchases() -> PlatformCallResult {
        guard let specId, let catalog else { return .failure(.unavailable, Self.noCatalog) }
        do {
            if let text = try store.load(id: specId) { adopt(text, catalog) }
        } catch {
            let message = "purchase store read failed (\(type(of: error)))"
            log(message)
            return .failure(.platformError, message)
        }
        return .success(session.restored)
    }

    /// The host's `commerce.entitlementsChanged`; it is an event only when an entitlement changed.
    func simulate(_ event: PlatformEvent) -> Bool {
        guard event.event == Self.changedEvent, let catalog else { return false }
        let step = session.simulate(event.data, catalog, nowMs: clock.nowMilliseconds)
        guard step.failure == nil else { return false }
        if step.session != session { keep(step.session) }
        simulatedEvent = step.event
        return true
    }

    func refusal(_ event: PlatformEvent) -> String? {
        guard let catalog else { return Self.noCatalog }
        return session.simulate(event.data, catalog, nowMs: clock.nowMilliseconds).failure?.message
    }

    func delivered(_: PlatformEvent) -> JSONValue? {
        defer { simulatedEvent = nil }
        return simulatedEvent
    }

    /// The host stepped the prototype's clock: every subscription ends that much sooner.
    func advance(by milliseconds: Int) {
        guard !session.endsAtMs.isEmpty else { return }
        let sooner = session.sooner(by: milliseconds)
        if !endOver(from: sooner) { keep(sooner) }
    }

    /// Deletes `id`'s record and empties the prototype showing it; how many were stored.
    func clear(id: String) throws -> Int {
        let deleted = try store.delete(id: id)
        if id == specId { hold(PrototypeStoreSession()) }
        return deleted ? 1 : 0
    }

    /// Ends what is over in `from`, reporting each; false when nothing is.
    @discardableResult
    private func endOver(from: PrototypeStoreSession) -> Bool {
        let (left, over) = from.expired(nowMs: clock.nowMilliseconds)
        guard !over.isEmpty else { return false }
        keep(left)
        over.forEach(report)
        return true
    }

    private func report(_ change: JSONValue) {
        let event = PlatformEvent(event: Self.changedEvent, data: change)
        if let listener { listener.yield(event) } else { unheard.append(event) }
    }

    /// Holds `next` even when the store refuses it: the next launch then ends the same again.
    private func keep(_ next: PrototypeStoreSession) {
        if let specId { guarded("write") { try store.save(id: specId, text: next.stored()) } }
        hold(next)
    }

    private func hold(_ next: PrototypeStoreSession) {
        session = next
        expiry?.cancel()
        expiry = nil
        guard let end = next.endsAtMs.values.min() else { return }
        // The wall clock in short steps: a timer doesn't count while the device sleeps.
        let left = max(0, end - clock.nowMilliseconds)
        expiry = clock.schedule(afterMilliseconds: min(left, Self.expiryStepMs)) { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                if !self.endOver(from: self.session) { self.hold(self.session) }
            }
        }
    }

    @discardableResult
    private func guarded<T>(_ what: String, _ body: () throws -> T) -> T? {
        do { return try body() } catch {
            log("purchase store \(what) failed (\(type(of: error)))")
            return nil
        }
    }

    private func newId() -> String { "txn-\(ids.next())" }
}

private extension PlatformCall {
    var productId: String { args["productId"]?.stringValue ?? "" }
}

extension PrototypeCommerceModule: PrototypePlatformReportModeSource {
    var platformReportMode: PrototypePlatformReport.Mode? { .fake }
}
