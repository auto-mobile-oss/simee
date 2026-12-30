import Foundation

/// Tasks never deliver inside the interaction that starts them. Main-actor callbacks commit a
/// complete transition without suspension, serializing event handlers, completions and taps.
@MainActor
final class PrototypePlatformDriver {
    let registry: PrototypePlatformRegistry
    var realtime: PrototypeRealtimeModule?
    private let clock: any PrototypeClock
    private var calls: [String: Task<Void, Never>] = [:]
    private var deadlines: [String: any PrototypeTimerHandle] = [:]
    private var started: [String: Int] = [:]
    private var subscriptions: [String: Task<Void, Never>] = [:]
    private var observing = false
    private var outcomes = PrototypePlatformOutcomes()
    /// The call, its result, how long it took and whether the host chose the result.
    var onComplete: ((String, PlatformCallResult, Int, Bool) -> Void)?
    /// Whether `/data` can take a call's result, asked before a staged module changes anything.
    var accepts: ((String, PlatformCallResult, Int, Bool) -> Bool)?
    var onEvent: ((PlatformEvent) -> Void)?
    var onState: (([String: JSONValue]) -> Void)?

    init(registry: PrototypePlatformRegistry, clock: any PrototypeClock) {
        self.registry = registry
        self.clock = clock
    }

    func simulate(id: String, event: String, data: JSONValue, session: PrototypeSession) -> String? {
        PrototypePlatformSimulation.apply(
            id: id, event: event, data: data, session: session, registry: registry, realtime: realtime,
            refresh: { onState?(registry.snapshot) }
        ) {
            onState?(registry.snapshot)
            onEvent?($0)
        }
    }

    /// Delivers a simulated push to the shown prototype.
    func push(id: String, push: JSONValue, appState: String, session: PrototypeSession)
        async -> Result<PrototypePushDelivery.Outcome, PrototypeSimulationRefusal>
    {
        await PrototypePlatformSimulation.push(
            id: id, push: push, appState: appState, session: session, registry: registry
        ) {
            onState?(registry.snapshot)
            onEvent?($0)
        }
    }

    func queueCallOutcome(id: String, call: String, outcome: JSONValue, session: PrototypeSession) -> String? {
        if let refusal = PrototypePlatformSimulation.callRefusal(
            id: id,
            call: call,
            session: session,
            registry: registry,
            realtime: realtime
        ) {
            return refusal
        }
        if let result = outcome.objectFields?["result"], let refusal = scripting(call)?.refusal(
            call: call, result: result
        ) { return refusal }
        return outcomes.enqueue(call: call, outcome: outcome)
    }

    /// The module that reads a result the host queued for `call`, when it isn't the result itself.
    private func scripting(_ call: String) -> (any PrototypeScriptedResultModule)? {
        registry.modules[String(call.prefix(while: { $0 != "." }))] as? any PrototypeScriptedResultModule
    }

    /// A write changed `/data`: a queued player's items follow it.
    func dataChanged(_ spec: PrototypeSpec?) {
        if registry.configureMedia(for: spec, fresh: false) { onState?(registry.snapshot) }
    }

    /// What the host queued and set ends with the show.
    func clearOutcomes() {
        outcomes.clear()
        registry.clearSimulation()
        registry.audioRecorder?.endShow()
    }

    func subscribe() {
        if !observing {
            observing = true
            registry.retainSources()
        }
        for name in registry.modules.keys.sorted() where subscriptions[name] == nil {
            guard let module = registry.modules[name] else { continue }
            let stream = module.events
            subscriptions[name] = Task { [weak self] in
                for await event in stream {
                    guard !Task.isCancelled, let self else { break }
                    if event.event == PlatformEvent.stateRefresh(name).event {
                        onState?(registry.snapshot)
                        continue
                    }
                    guard event.event.hasPrefix(name + "."),
                          PrototypePlatformValidator.modules[name]?.events.contains(
                              String(event.event.dropFirst(name.count + 1))
                          ) == true else { continue }
                    onState?(registry.snapshot)
                    onEvent?(event)
                }
            }
        }
    }

    /// Seed before publishing a show. A rejected seed leaves the previous configuration listening
    /// again; the caller subscribes after publishing a successful show.
    func seedForShow(
        _ spec: PrototypeSpec,
        previousLocationBlock: JSONValue?,
        previousSensorsBlock: JSONValue?,
        previousSpec: PrototypeSpec? = nil,
        reset: Bool = false,
        previousSessionID: Int,
        sessionID: Int,
        snapshot: () -> [String: JSONValue]
    )
        throws -> PrototypeSpec
    {
        resetSessionEvents()
        registry.clearSimulation()
        // Before the snapshot, so the new show doesn't start with the old one's recording.
        registry.audioRecorder?.endShow()
        registry.configure(locationBlock: spec.locationBlock)
        registry.configure(sensorsBlock: spec.sensorsBlock, sessionID: sessionID)
        // A show of the same prototype goes on with its players, as it keeps each pager's page.
        registry.configureMedia(for: spec, startsOver: reset || previousSpec?.id != spec.id)
        registry.configureAuth(for: spec)
        registry.configureCommerce(for: spec)
        do {
            return try spec.replacingPlatform(snapshot())
        } catch {
            registry.configure(locationBlock: previousLocationBlock)
            registry.configure(sensorsBlock: previousSensorsBlock, sessionID: previousSessionID)
            registry.configureMedia(for: previousSpec)
            registry.configureAuth(for: previousSpec)
            registry.configureCommerce(for: previousSpec)
            subscribe()
            throw error
        }
    }

    /// Only the session-configured built-ins need fresh streams. Preserve global and host-supplied
    /// streams across shows: cancelling an iterator permanently terminates that AsyncStream.
    func resetSessionEvents() {
        for (name, module) in registry.modules
            where module is PrototypeSensorsModule || module is PrototypeLocationModule
            || module is PrototypeFakeMediaModule || module is PrototypeMediaModule
            || module is PrototypeAuthModule
            || module is PrototypeCommerceModule
            || module is PrototypeAudioRecorderModule
        {
            subscriptions.removeValue(forKey: name)?.cancel()
        }
    }

    func resetNotificationEvents() {
        subscriptions.removeValue(forKey: "notifications")?.cancel()
    }

    func stopEvents() {
        guard observing else { return }
        observing = false
        subscriptions.values.forEach { $0.cancel() }
        subscriptions = [:]
        registry.releaseSources()
    }

    func perform(_ commands: [PrototypePlatformCommand]) {
        var ending: [String: Task<Void, Never>] = [:]
        for command in commands {
            switch command {
            case let .cancel(id):
                ending[id] = calls[id]
                cancel(id)
            case let .start(job): start(job, after: job.supersedes.compactMap { ending[$0] })
            }
        }
    }

    private func start(_ job: PrototypePlatformJob, after superseded: [Task<Void, Never>]) {
        let id = job.call.callId
        started[id] = clock.nowMilliseconds
        if Self.hasDeadline(job.call.call), !job.waitsForUser {
            deadlines[id] = clock.schedule(afterMilliseconds: job.timeoutMs) { [weak self] in
                MainActor.assumeIsolated {
                    self?.finish(id, .failure(.timeout, "Platform call timed out"))
                }
            }
        }
        let registry = registry
        let scriptedResult = outcomes.hasQueued(call: job.call.call)
            ? Self.invalidArguments(job.call) ?? outcomes.consume(call: job.call.call).map { answer(job.call, $0) }
            : nil
        let realtime = realtime
        calls[id] = Task { [weak self] in
            for older in superseded { await older.value }
            guard !Task.isCancelled else { return }
            let result: PlatformCallResult
            let name = job.call.moduleName
            let resolved: (any PrototypePlatformModule)? = name == "realtime" ? realtime : registry.modules[name]
            var simulated = scriptedResult != nil
            if let scriptedResult { result = scriptedResult }
            else if let module = resolved {
                switch module.availability() {
                case .ready:
                    if let invalid = Self.invalidArguments(job.call) { result = invalid }
                    else {
                        simulated = (module as? any PrototypeSimulatedModule)?.simulating == true
                        result = await module.call(job.call)
                    }
                case let .unavailable(reason): result = .failure(.unavailable, reason)
                case .needsPermission: result = .failure(.permissionDenied, "Permission is required")
                }
            } else { result = .failure(.unsupported, "Platform module is not registered") }
            guard let self else { return }
            let duration = max(0, clock.nowMilliseconds - (started[id] ?? clock.nowMilliseconds))
            // A cancelled call changes nothing: `finish` drops its result too.
            finish(
                id,
                calls[id] == nil ? result : committed(job.call, result, duration, simulated),
                simulated: simulated
            )
        }
    }

    private func stagedModule(_ call: PlatformCall) -> (any PrototypeStagedCallModule)? {
        registry.modules[call.moduleName] as? any PrototypeStagedCallModule
    }

    /// A queued outcome as the call gets it, since what it means can depend on the call: a queued pick
    /// names media items (#4055), and a queued sign-in or purchase still takes effect (#4094).
    private func answer(_ call: PlatformCall, _ outcome: PlatformCallResult) -> PlatformCallResult {
        if let module = stagedModule(call) { return module.outcome(call, outcome) }
        guard case let .success(value) = outcome, let module = scripting(call.call) else { return outcome }
        return module.scripted(call, result: value)
    }

    /// A staged module's change waits for the write: a result `/data` can't hold signs nobody in, and a
    /// session the store refuses fails the call.
    private func committed(_ call: PlatformCall, _ result: PlatformCallResult, _ duration: Int, _ simulated: Bool)
        -> PlatformCallResult
    {
        guard let module = stagedModule(call) else { return result }
        guard case .success = result, accepts?(call.callId, result, duration, simulated) ?? true else {
            module.discard(call.callId)
            return result
        }
        return module.commit(call.callId) ?? result
    }

    /// Permission prompts, the account chooser and the purchase sheet wait for the user, including when
    /// the action specifies timeoutMs. `audioRecorder.start` can show the microphone's prompt.
    nonisolated static func hasDeadline(_ call: String) -> Bool {
        ![
            "permissions.request", "audioRecorder.start", PrototypeAuthModule.signIn, PrototypeCommerceModule.purchase,
        ].contains(call)
    }

    nonisolated static func invalidArguments(_ call: PlatformCall) -> PlatformCallResult? {
        let parts = call.call.split(separator: ".")
        guard parts.count == 2,
              let definition = PrototypePlatformValidator.modules[String(parts[0])]?.calls[String(parts[1])]
        else { return .failure(.unsupported, "Unknown platform call") }
        for name in Set(definition.args.keys).union(call.args.keys) {
            guard let rule = definition.args[name] else { return .failure(.invalidArgs, "Unknown argument: \(name)") }
            guard let value = call.args[name] else {
                if rule.optional { continue }
                return .failure(.invalidArgs, "Missing argument: \(name)")
            }
            do { try PrototypePlatformValidator.check(value, rule.rule, path: name) }
            catch { return .failure(.invalidArgs, "Invalid argument: \(name)") }
        }
        if call.call == "links.open",
           let error = PrototypeLinks.argumentsError(call.args, path: "args", resolved: true)
        {
            return .failure(.invalidArgs, error.message)
        }
        if call.call == "share.open",
           let error = PrototypeShare.argumentsError(call.args, path: "args", resolved: true)
        {
            return .failure(.invalidArgs, error.message)
        }
        return nil
    }

    private func finish(_ id: String, _ result: PlatformCallResult, simulated: Bool = false) {
        guard calls[id] != nil else { return }
        let duration = max(0, clock.nowMilliseconds - (started[id] ?? clock.nowMilliseconds))
        cancel(id)
        onState?(registry.snapshot)
        onComplete?(id, result, duration, simulated)
    }

    private func cancel(_ id: String) {
        calls.removeValue(forKey: id)?.cancel()
        deadlines.removeValue(forKey: id)?.cancel()
        started[id] = nil
    }

    func settled() async {
        for task in Array(calls.values) {
            await task.value
        }
    }

    deinit {
        for task in subscriptions.values {
            task.cancel()
        }
        for task in calls.values {
            task.cancel()
        }
    }
}
