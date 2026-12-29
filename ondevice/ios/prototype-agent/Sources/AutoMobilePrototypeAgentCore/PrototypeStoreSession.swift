import Foundation

/// The fake store around `PrototypePurchaseOutcome` (#4094): what the catalog says, when a subscription
/// ends, what is stored and what the host may change. The twin of Kotlin's `PrototypeStoreSession`; both
/// replay `test/fixtures/prototype-store/`.
struct PrototypeStoreSession: Equatable, Sendable {
    typealias Reducer = PrototypePurchaseOutcome

    /// What a purchase or an approved transaction reports as its `change`; the rest are the host's.
    static let purchased = "purchased"
    static let expire = "expire"
    private static let active = "active"
    private static let subscription = "subscription"
    private static let entitlementStatuses = [active, "gracePeriod", "billingRetry"]
    private static let resolutions = ["approved", "declined"]
    static let eventShape = "commerce.entitlementsChanged takes {productId, change: "
        + Reducer.entitlementChanges.joined(separator: "|") + "} or {transactionId, resolution: "
        + resolutions.joined(separator: "|") + "}"

    /// A period has a fixed length, so that both platforms and every test end it at the same time.
    private struct Period {
        let ms: Int
        let length: String
        let every: String

        init?(_ text: String?) {
            guard let text, let unit = text.last, let count = Int(text.dropFirst().dropLast()) else { return nil }
            let (days, word) = switch unit {
            case "D": (1, "day")
            case "W": (7, "week")
            case "M": (30, "month")
            default: (365, "year")
            }
            ms = count * days * 86_400_000
            length = count == 1 ? "1 \(word)" : "\(count) \(word)s"
            every = count == 1 ? "per \(word)" : "every \(length)"
        }
    }

    /// One product of the root `commerce` block.
    struct Item: Equatable, Sendable {
        let id: String
        let title: String
        let kind: String
        /// How long a renewal holds; nil for what does not end by itself.
        let periodMs: Int?
        /// How long a purchase holds: the trial comes before the first paid period.
        let termMs: Int?
        /// The price in the block's own digits and currency code.
        let terms: String

        init?(_ block: JSONValue) {
            guard let fields = block.objectFields, let id = fields["id"]?.stringValue else { return nil }
            self.id = id
            title = fields["title"]?.stringValue ?? ""
            kind = fields["kind"]?.stringValue ?? ""
            let period = Period(fields["period"]?.stringValue)
            let trial = Period(fields["trialPeriod"]?.stringValue)
            periodMs = kind == PrototypeStoreSession.subscription ? period?.ms : nil
            termMs = periodMs.map { $0 + (trial?.ms ?? 0) }
            let price = fields["price"]?.objectFields
            let amount = "\(price?["amount"]?.stringValue ?? "") \(price?["currency"]?.stringValue ?? "")"
            let paid = [amount, period?.every].compactMap(\.self).joined(separator: " ")
            terms = trial.map { "\($0.length) free, then \(paid)" } ?? paid
        }
    }

    /// The root `commerce` block of a validated spec.
    struct Catalog: Sendable {
        let items: [Item]
        let products: [Reducer.Product]

        init(block: JSONValue) {
            if case let .array(listed)? = block.objectFields?["products"] { items = listed.compactMap(Item.init) }
            else { items = [] }
            products = items.map { Reducer.Product(id: $0.id, kind: $0.kind) }
        }

        func item(_ id: String) -> Item? { items.first { $0.id == id } }
    }

    struct Failure: Equatable, Sendable {
        let code: PlatformErrorCode
        let message: String
    }

    /// `failure` leaves the session as it was; `event` is what `entitlementsChanged` carries.
    struct Step {
        let session: PrototypeStoreSession
        var result: JSONValue?
        var failure: Failure?
        var event: JSONValue?
    }

    var state = Reducer.State()
    /// The active subscriptions that end by themselves.
    var endsAtMs: [String: Int] = [:]

    private struct Stored: Codable {
        struct Held: Codable {
            let status: String
            let endsAtMs: Int?
        }

        struct Last: Codable {
            let transactionId: String
            let productId: String
            let status: String
        }

        let entitlements: [String: Held]
        let lastTransaction: Last?

        func encode(to encoder: any Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            try container.encode(entitlements, forKey: .entitlements)
            // Written as null, as Kotlin does.
            try container.encode(lastTransaction, forKey: .lastTransaction)
        }
    }

    /// The text the secure store keeps.
    func stored() -> String {
        let fields = Stored(
            entitlements: state.entitlements.reduce(into: [:]) {
                $0[$1.key] = .init(status: $1.value, endsAtMs: endsAtMs[$1.key])
            },
            lastTransaction: state.lastTransaction.map {
                .init(transactionId: $0.transactionId, productId: $0.productId, status: $0.status)
            }
        )
        // Strings and integers always encode.
        return (try? JSONEncoder().encode(fields)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    /// The stored session; nil when there is none or it can't be read.
    static func parse(_ stored: String?) -> Self? {
        // The decoder's error can quote its input, so it stops here.
        guard let stored, let fields = try? JSONDecoder().decode(Stored.self, from: Data(stored.utf8)),
              fields.entitlements.values.allSatisfy({ entitlementStatuses.contains($0.status) })
        else { return nil }
        return Self(
            state: Reducer.State(
                entitlements: fields.entitlements.mapValues(\.status),
                lastTransaction: fields.lastTransaction.map {
                    .init(transactionId: $0.transactionId, productId: $0.productId, status: $0.status)
                }
            ),
            endsAtMs: fields.entitlements.compactMapValues(\.endsAtMs)
        )
    }

    /// Drops, without an event, what a changed catalog no longer sells or no longer sells that way.
    func listed(in catalog: Catalog) -> Self {
        var next = self
        next.state.entitlements = state.entitlements.filter { id, status in
            switch catalog.item(id)?.kind {
            case Self.subscription: true
            case "nonConsumable": status == Self.active
            default: false
            }
        }
        if let last = state.lastTransaction, catalog.item(last.productId) == nil { next.state.lastTransaction = nil }
        next.endsAtMs = endsAtMs.filter { id, _ in
            next.state.entitlements[id] == Self.active && catalog.item(id)?.kind == Self.subscription
        }
        return next
    }

    /// Every end comes `ms` closer: how the host's step of the prototype's clock reaches them.
    func sooner(by ms: Int) -> Self {
        var next = self
        next.endsAtMs = endsAtMs.mapValues { $0 - ms }
        return next
    }

    /// Ends every subscription whose time is up, with the event of each.
    func expired(nowMs: Int) -> (session: Self, events: [JSONValue]) {
        var next = self
        let over = endsAtMs.filter { $0.value <= nowMs }.keys.sorted()
        for id in over {
            next.state.entitlements[id] = nil
            next.endsAtMs[id] = nil
        }
        return (next, over.map { Self.event($0, Self.expire) })
    }

    /// Why `productId` can't be bought at all, known before the sheet asks.
    func refusal(_ productId: String, _ catalog: Catalog) -> Failure? {
        buy(productId, catalog, .result(status: Self.purchased, transactionId: "-"), nowMs: 0).failure
    }

    /// What the sheet or the host answered: `{status, transactionId?}`, with `newId` for the id.
    static func outcome(_ result: JSONValue?, newId: String) -> Reducer.Outcome {
        let fields = result?.objectFields
        guard let status = fields?["status"]?.stringValue, Reducer.statuses.contains(status) else {
            return failed("platform_error", "the purchase result's status must be purchased, deferred or pending")
        }
        guard let given = fields?["transactionId"] else { return .result(status: status, transactionId: newId) }
        guard let id = given.stringValue else { return failed("platform_error", "Invalid transaction id") }
        return .result(status: status, transactionId: id)
    }

    static func failed(_ code: String, _ message: String) -> Reducer.Outcome {
        .failure(.init(code: code, message: message))
    }

    func buy(_ productId: String, _ catalog: Catalog, _ outcome: Reducer.Outcome, nowMs: Int) -> Step {
        settled(
            Reducer.purchase(catalog.products, state, productId, outcome), productId, Self.purchased,
            termMs: catalog.item(productId)?.termMs, nowMs: nowMs
        )
    }

    /// The host's `commerce.entitlementsChanged`: `{productId, change}` for a held product, or
    /// `{transactionId, resolution}` for the open `deferred` or `pending` transaction.
    func simulate(_ data: JSONValue, _ catalog: Catalog, nowMs: Int) -> Step {
        let fields = data.objectFields ?? [:]
        if fields.count == 2, let productId = fields["productId"]?.stringValue,
           let change = fields["change"]?.stringValue, Reducer.entitlementChanges.contains(change)
        {
            return settled(
                Reducer.entitlementChange(catalog.products, state, productId, change), productId, change,
                termMs: catalog.item(productId)?.periodMs, nowMs: nowMs
            )
        }
        if fields.count == 2, let transactionId = fields["transactionId"]?.stringValue,
           let resolution = fields["resolution"]?.stringValue, Self.resolutions.contains(resolution)
        {
            let open = state.lastTransaction?.productId ?? ""
            return settled(
                Reducer.resolve(catalog.products, state, transactionId, resolution), open, Self.purchased,
                termMs: catalog.item(open)?.termMs, nowMs: nowMs
            )
        }
        return Step(session: self, failure: Failure(code: .invalidArgs, message: Self.eventShape))
    }

    /// The contract's closed error codes have no `alreadyOwned`: it is a `platform_error` there.
    private func settled(
        _ step: Reducer.Step, _ productId: String, _ change: String, termMs: Int?, nowMs: Int
    )
        -> Step
    {
        if let error = step.error {
            let code: PlatformErrorCode = error.code == PlatformErrorCode.cancelled.rawValue ? .cancelled
                : .platformError
            return Step(session: self, failure: Failure(code: code, message: error.message))
        }
        var next = Self(state: step.state, endsAtMs: endsAtMs)
        if step.state.entitlements[productId] != Self.active { next.endsAtMs[productId] = nil }
        else if step.entitlementsChanged || change == "renew" {
            next.endsAtMs[productId] = termMs.map { nowMs + $0 }
        }
        return Step(
            session: next,
            result: step.into.map {
                .object(["status": .string($0.status), "transactionId": .string($0.transactionId)])
            },
            event: step.entitlementsChanged ? Self.event(productId, change) : nil
        )
    }

    private static func event(_ productId: String, _ change: String) -> JSONValue {
        .object(["productId": .string(productId), "change": .string(change)])
    }

    /// `/platform/commerce`.
    var platformState: [String: JSONValue] {
        let last = state.lastTransaction.map {
            JSONValue.object([
                "transactionId": .string($0.transactionId), "productId": .string($0.productId),
                "status": .string($0.status),
            ])
        }
        return ["entitlements": entitlements, "lastTransaction": last ?? .null]
    }

    /// What `commerce.restore` answers: the entitlements held, under the state's own name.
    var restored: JSONValue { .object(["entitlements": entitlements]) }

    private var entitlements: JSONValue { .object(state.entitlements.mapValues(JSONValue.string)) }
}
