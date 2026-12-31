import Foundation

/// Availability is descriptive; permission prompting belongs to the permission runtime.
public enum PlatformAvailability: Equatable, Sendable {
    case ready
    case unavailable(String)
    case needsPermission([String])
}

public enum PlatformErrorCode: String, Sendable {
    case unsupported, unavailable, cancelled, timeout
    case permissionDenied = "permission_denied"
    case invalidArgs = "invalid_args"
    case tooManyInFlight = "too_many_in_flight"
    case platformError = "platform_error"
}

public struct PlatformCall: Equatable, Sendable {
    public let callId: String
    public let call: String
    public let args: [String: JSONValue]

    var moduleName: String { String(call.prefix(while: { $0 != "." })) }
}

public enum PlatformCallResult: Equatable, Sendable {
    case success(JSONValue)
    case failure(PlatformErrorCode, String)
}

public struct PlatformEvent: Equatable, Sendable {
    public let event: String
    public let data: JSONValue
    let simulated: Bool
    /// What the host's event says in place of `data`, for a push (#4093).
    let reported: JSONValue?

    public init(event: String, data: JSONValue) {
        simulated = false
        reported = nil
        self.event = event
        self.data = data
    }
}

extension PlatformEvent {
    init(simulating event: String, data: JSONValue, reported: JSONValue? = nil) {
        self.event = event
        self.reported = reported
        self.data = data
        simulated = true
    }

    /// A module's own signal that its state changed with no authored event to deliver: the driver
    /// refreshes `/platform` and runs no handler. The name is outside the contract's event names.
    static func stateRefresh(_ module: String) -> PlatformEvent {
        PlatformEvent(event: "\(module).$state", data: .null)
    }
}

/// Modules run on the same actor as interactions. Snapshots must be JSON objects; events notify
/// the driver to refresh state. A module must cooperate with task cancellation and bound its stream.
@MainActor
public protocol PrototypePlatformModule: Sendable {
    var name: String { get }
    var capability: String { get }
    var requiredInfoPlistKeys: [String] { get }
    func configure(root: JSONValue?)
    func availability() -> PlatformAvailability
    func call(_ call: PlatformCall) async -> PlatformCallResult
    var events: AsyncStream<PlatformEvent> { get }
    var state: [String: JSONValue] { get }
    /// Releases observations after the final driver stops; later reads may start them again.
    func stop()
    var supportsSimulation: Bool { get }
    /// Apply state without yielding to events; the runtime delivers the accepted event once.
    /// Returning false must leave state untouched.
    func simulate(_ event: PlatformEvent) -> Bool
}

extension PrototypePlatformModule {
    public var requiredInfoPlistKeys: [String] { [] }
    public var supportsSimulation: Bool { false }
    public func simulate(_: PlatformEvent) -> Bool { false }
    public func stop() {}
    public func configure(root _: JSONValue?) {}
}

@MainActor
public protocol PrototypeBundleReader {
    func containsInfoPlistKey(_ key: String) -> Bool
}

public struct PrototypeMainBundleReader: PrototypeBundleReader {
    public init() {}
    public func containsInfoPlistKey(_ key: String) -> Bool {
        Bundle.main.object(forInfoDictionaryKey: key) != nil
    }
}

/// Immutable membership and identity: withheld modules never contribute capabilities or state.
/// The existing read-only device seam sits beside this registry and owns `/platform/device`.
@MainActor
public final class PrototypePlatformRegistry {
    public static let empty = PrototypePlatformRegistry()

    let modules: [String: any PrototypePlatformModule]
    private var observers = 0
    private var embeddedRegistry: PrototypePlatformRegistry?
    private let parent: PrototypePlatformRegistry?
    // Only presentation registries own these modules, even when the list is empty.
    private let presentationModules: [any PrototypePlatformModule]?

    func retainSources() {
        observers += 1
        parent?.retainSources()
    }

    func releaseSources() {
        guard observers > 0 else { return }
        observers -= 1
        if observers == 0 {
            if parent == nil { modules.values.forEach { $0.stop() } }
            else { presentationModules?.forEach { $0.stop() } }
        }
        // Global status streams outlive any one presentation; scoped streams stop independently.
        parent?.releaseSources()
    }

    public init(
        modules: [any PrototypePlatformModule] = [],
        bundle: any PrototypeBundleReader = PrototypeMainBundleReader()
    ) {
        var accepted: [String: any PrototypePlatformModule] = [:]
        for module in modules where module.name != "device" && accepted[module.name] == nil {
            guard module.requiredInfoPlistKeys.allSatisfy(bundle.containsInfoPlistKey) else { continue }
            accepted[module.name] = module
        }
        self.modules = accepted
        if let media = accepted["media"] as? PrototypeMediaModule {
            (accepted["cast"] as? PrototypeCastModule)?.use(media)
        }
        parent = nil
        presentationModules = nil
    }

    private init(
        modules: [String: any PrototypePlatformModule],
        parent: PrototypePlatformRegistry,
        presentationModules: [any PrototypePlatformModule]? = nil
    ) {
        self.modules = modules
        self.parent = parent
        self.presentationModules = presentationModules
    }

    /// A model owns this registry's snapshots and streams for its lifetime. Read-only device status
    /// remains global; authored sensor/location configuration and pending calls are presentation-local.
    func forPresentation() -> PrototypePlatformRegistry {
        if presentationModules != nil, let parent { return parent.forPresentation() }
        var scoped = modules
        var owned: [any PrototypePlatformModule] = []
        if let sensors = modules["sensors"] as? PrototypeSensorsModule {
            let module = sensors.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let location = modules["location"] as? PrototypeLocationModule {
            let module = location.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        // A simulated reading shows in one presentation; the source under it is shared.
        for module in modules.values where module is PrototypeDeviceStatusModule || module is PrototypeConnectivityModule {
            let session = PrototypeStatusSession(module)
            scoped[session.name] = session
            owned.append(session)
        }
        if modules["webview"] is PrototypeWebViewModule {
            let module = PrototypeWebViewModule()
            scoped[module.name] = module
            owned.append(module)
        }
        // Each presentation reports its own restored `locked` flag; the Keychain store is shared.
        if let secureStorage = modules["secureStorage"] as? PrototypeSecureStorageModule {
            let module = PrototypeSecureStorageModule(store: secureStorage.store)
            scoped[module.name] = module
            owned.append(module)
        }
        if let auth = modules["auth"] as? PrototypeAuthModule {
            let module = auth.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let commerce = modules["commerce"] as? PrototypeCommerceModule {
            let module = commerce.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let share = modules["share"] as? PrototypeShareModule {
            let module = share.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let media = modules["media"] as? PrototypeFakeMediaModule {
            let module = media.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let media = modules["media"] as? PrototypeMediaModule {
            let module = media.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let cast = modules["cast"] as? PrototypeCastModule {
            let module = cast.forPresentation()
            if let media = scoped["media"] as? PrototypeMediaModule { module.use(media) }
            scoped[module.name] = module
            owned.append(module)
        }
        if let ble = modules["ble"] as? PrototypeBleModule {
            let module = ble.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        if let recorder = modules["audioRecorder"] as? PrototypeAudioRecorderModule {
            let module = recorder.forPresentation()
            scoped[module.name] = module
            owned.append(module)
        }
        return PrototypePlatformRegistry(modules: scoped, parent: self, presentationModules: owned)
    }

    private init(acceptedModules: [String: any PrototypePlatformModule]) {
        modules = acceptedModules
        parent = nil
        presentationModules = nil
    }

    /// Back to the device's own readings, for another show.
    func clearSimulation() {
        modules.values.forEach { ($0 as? any PrototypeSimulatedModule)?.clearSimulation() }
    }

    /// The voice note recorder (#4055), where this runtime has one.
    var audioRecorder: PrototypeAudioRecorderModule? { modules["audioRecorder"] as? PrototypeAudioRecorderModule }

    public func configure(locationBlock: JSONValue?) {
        modules["location"]?.configure(root: locationBlock)
    }

    public func configure(sensorsBlock: JSONValue?) {
        configure(sensorsBlock: sensorsBlock, sessionID: 0)
    }

    func configure(sensorsBlock: JSONValue?, sessionID: Int = 0) {
        if let sensors = modules["sensors"] as? PrototypeSensorsModule {
            sensors.configure(root: sensorsBlock, sessionID: sessionID)
        } else { modules["sensors"]?.configure(root: sensorsBlock) }
    }

    func configureNotifications(for spec: PrototypeSpec?) {
        (modules["notifications"] as? PrototypeNotificationsModule)?
            .configure(prototypeId: spec?.id, block: spec?.notificationsBlock)
    }

    /// Give the media players what the spec declares; `fresh` is a show, not a change of what is shown.
    /// With `startsOver` no player keeps its position. Returns whether `/platform/media` changed.
    @discardableResult
    func configureMedia(for spec: PrototypeSpec?, fresh: Bool = true, startsOver: Bool = false) -> Bool {
        if let media = modules["media"] as? PrototypeMediaModule {
            return media.configure(spec, fresh: fresh, startsOver: startsOver)
        }
        return (modules["media"] as? PrototypeFakeMediaModule)?
            .configure(prototypeId: spec?.id, media: spec?.media, data: spec?.data) ?? false
    }

    /// Restores the shown spec's fake sign-in, before its first draw.
    func configureAuth(for spec: PrototypeSpec?) {
        (modules["auth"] as? PrototypeAuthModule)?.configure(for: spec)
    }

    /// Restores what the shown spec's fake store sold, before its first draw.
    func configureCommerce(for spec: PrototypeSpec?) {
        (modules["commerce"] as? PrototypeCommerceModule)?.configure(for: spec)
    }

    /// Why a spec that signs in or sells something can't show here; nil when it can or doesn't.
    func keychainRefusal(for spec: PrototypeSpec) -> String? {
        let kept = [("auth", "session"), ("commerce", "purchases")]
        guard let (name, what) = kept.first(where: {
            spec.declaredPlatform.contains($0.0) && modules[$0.0] == nil
        }) else { return nil }
        return "The \(name) platform module keeps its \(what) in the Keychain, which this app can't use. Launch the agent in an app that is signed with an application identifier."
    }

    /// Where `share.open` reads the presented prototype's images and files.
    func useShareAssets(_ assets: @escaping () -> (any PrototypeUploadAssetSource)?) {
        (modules["share"] as? PrototypeShareModule)?.assets = assets
    }

    func notificationRefusal(for spec: PrototypeSpec) -> String? {
        guard spec.requiresNotifications, modules["notifications"] == nil else { return nil }
        return "The notifications platform module requires the standalone iOS Prototype Viewer. Use prototype save with an icon to install the per-prototype Viewer app."
    }

    public var supportsSimulation: Bool { modules.values.contains { $0.supportsSimulation } }

    /// What an agent with a module that can be simulated advertises.
    static let simulationCapabilities = [
        PrototypeAgentProtocol.platformSimulationCapability,
        PrototypeAgentProtocol.simulatePlatformRequest,
        PrototypeAgentProtocol.platformOutcomesCapability,
        PrototypeAgentProtocol.queueCallOutcomeRequest,
    ]

    /// `realtime`'s capabilities, when the presentation keeps that module: it isn't registered here, and
    /// its frames can be simulated.
    func realtimeCapabilities() -> [String] {
        PrototypeRealtimeConfig.capabilities + (supportsSimulation ? [] : Self.simulationCapabilities)
    }

    public var capabilities: [String] {
        let simulation = supportsSimulation ? Self.simulationCapabilities : []
        let moduleCapabilities = modules.values.flatMap { module in
            (module as? PrototypeNotificationsModule)?.capabilities ?? [module.capability]
        } + modules.values.flatMap { ($0 as? PrototypeInjectedMediaModule)?.otherCapabilities ?? [] }
            + (modules["media"] is PrototypeFakeMediaModule ? [PrototypeFakeMediaModule.queueCapability] : [])
            + ((modules["media"] as? PrototypeMediaModule)?.moreCapabilities ?? [])
        return Set(moduleCapabilities + simulation).sorted()
    }

    /// Launch-only test membership, with environment injected by the agent factory.
    func withTestHooks(environment: [String: String]) -> PrototypePlatformRegistry {
        guard PrototypeTestHooks.isEnabled(environment: environment) else { return self }
        var registered = modules
        if registered["test"] == nil { registered["test"] = PrototypeTestPlatformModule() }
        return PrototypePlatformRegistry(acceptedModules: registered)
    }

    // Production membership lives here so pure core tests exercise the same factories as UIKit.
    static func feedbackModules(
        haptics: any PrototypeHapticsPlayer,
        sound: any PrototypeSoundPlayer,
        connectivity: any PrototypeConnectivitySource,
        links: any PrototypeLinkOpener,
        settings: any PrototypeSettingsURLOpener,
        bundle: any PrototypeBundleReader = PrototypeMainBundleReader(),
        deviceStatus: [any PrototypePlatformModule] = [],
        location: (any PrototypeLocationSource)? = nil,
        sensors: (any PrototypeSensorSource)? = nil,
        permissions: (any PrototypeNotificationAuthorizationSource)? = nil,
        permissionAuthorities: [String: any PrototypePermissionAuthority] = [:],
        biometric: (any PrototypeBiometricSource)? = nil,
        secureStorage: (any PrototypeSecureValueStore)? = nil,
        auth: (any PrototypeModuleStore)? = nil,
        commerce: (any PrototypeModuleStore)? = nil,
        share: (any PrototypeShareSheet)? = nil,
        media: PrototypeMediaModule? = nil,
        deviceMedia: PrototypeDeviceMedia? = nil,
        audioRecorder: PrototypeAudioRecorderModule? = nil
    )
        -> PrototypePlatformRegistry
    {
        var modules: [any PrototypePlatformModule] = [
            PrototypeHapticsModule(player: haptics),
            PrototypeSoundModule(player: sound),
            PrototypeConnectivityModule(source: connectivity),
            PrototypeLinksModule(opener: links),
            PrototypeSettingsModule(opener: settings),
            PrototypeBleModule(),
        ] + deviceStatus
        // The simulated route only (#4091), wherever there are players to cast.
        if let media { modules += [media, PrototypeCastModule()] }
        if let deviceMedia { modules += PrototypeInjectedMediaModule.all(deviceMedia) }
        if let audioRecorder { modules.append(audioRecorder) }
        if let auth { modules.append(PrototypeAuthModule(store: auth)) }
        if let commerce { modules.append(PrototypeCommerceModule(store: commerce)) }
        if let location { modules.append(PrototypeLocationModule(source: location, bundle: bundle)) }
        if let biometric { modules.append(PrototypeBiometricModule(source: biometric, bundle: bundle)) }
        if let sensors { modules.append(PrototypeSensorsModule(source: sensors, bundle: bundle)) }
        if let secureStorage { modules.append(PrototypeSecureStorageModule(store: secureStorage)) }
        if let share { modules.append(PrototypeShareModule(sheet: share)) }
        if let permissions {
            modules.append(PrototypePermissionsModule(
                source: permissions,
                authorities: permissionAuthorities,
                bundle: bundle
            ))
        }
        return PrototypePlatformRegistry(modules: modules, bundle: bundle)
    }

    static func systemModules(
        clipboard: any PrototypeClipboard,
        connectivity: any PrototypeConnectivitySource,
        links: any PrototypeLinkOpener,
        settings: any PrototypeSettingsURLOpener,
        bundle: any PrototypeBundleReader = PrototypeMainBundleReader(),
        deviceStatus: [any PrototypePlatformModule] = [],
        location: (any PrototypeLocationSource)? = nil,
        sensors: (any PrototypeSensorSource)? = nil,
        permissions: (any PrototypeNotificationAuthorizationSource)? = nil,
        permissionAuthorities: [String: any PrototypePermissionAuthority] = [:],
        biometric: (any PrototypeBiometricSource)? = nil,
        secureStorage: (any PrototypeSecureValueStore)? = nil,
        share: (any PrototypeShareSheet)? = nil,
        notifications: (any NotificationCenterClient)? = nil,
        webView: PrototypeWebViewModule? = nil,
        media: PrototypeMediaModule? = nil
    )
        -> PrototypePlatformRegistry
    {
        var modules: [any PrototypePlatformModule] = [
            PrototypeClipboardModule(clipboard: clipboard),
            PrototypeConnectivityModule(source: connectivity),
            PrototypeLinksModule(opener: links),
            PrototypeSettingsModule(opener: settings),
        ] + deviceStatus
        if let location { modules.append(PrototypeLocationModule(source: location, bundle: bundle)) }
        if let biometric { modules.append(PrototypeBiometricModule(source: biometric, bundle: bundle)) }
        if let sensors { modules.append(PrototypeSensorsModule(source: sensors, bundle: bundle)) }
        if let secureStorage { modules.append(PrototypeSecureStorageModule(store: secureStorage)) }
        if let share { modules.append(PrototypeShareModule(sheet: share)) }
        if let permissions {
            modules.append(PrototypePermissionsModule(
                source: permissions,
                authorities: permissionAuthorities,
                bundle: bundle
            ))
        }
        if let notifications { modules.append(PrototypeNotificationsModule(client: notifications)) }
        if let webView { modules.append(webView) }
        if let media { modules += [media, PrototypeCastModule()] }
        return PrototypePlatformRegistry(modules: modules, bundle: bundle)
    }

    var secureStorage: (any PrototypeSecureValueStore)? {
        (modules["secureStorage"] as? PrototypeSecureStorageModule)?.store
    }

    func withSecureStorage(_ store: any PrototypeSecureValueStore) -> PrototypePlatformRegistry {
        if presentationModules != nil, let parent { return parent.withSecureStorage(store) }
        let module = PrototypeSecureStorageModule(store: store)
        var scoped = modules
        scoped[module.name] = module
        return PrototypePlatformRegistry(modules: scoped, parent: self)
    }

    /// Embedded presentations cannot access the host application's Keychain through this runtime.
    var withoutSecureStorage: PrototypePlatformRegistry {
        guard modules["secureStorage"] != nil else { return self }
        if let embeddedRegistry { return embeddedRegistry }
        let registry = PrototypePlatformRegistry(acceptedModules: modules.filter { $0.key != "secureStorage" })
        embeddedRegistry = registry
        return registry
    }

    var snapshot: [String: JSONValue] {
        var snapshot = modules.mapValues { JSONValue.object($0.state) }
        if modules["notifications"] == nil, modules["permissions"] is PrototypePermissionsModule,
           let authorization = snapshot["permissions"]?.objectFields?["notifications"]
        {
            snapshot["notifications"] = .object(["authorization": authorization])
        }
        return snapshot
    }
}

struct PrototypePlatformJob: Sendable {
    let call: PlatformCall
    let timeoutMs: Int
    /// Whether the call may wait for the user without a deadline; see `runPlatform`.
    var waitsForUser = false
    /// The calls this one cancelled. It waits for them to end, since they may hold a sheet it needs.
    var supersedes: [String] = []
}

enum PrototypePlatformCommand {
    case start(PrototypePlatformJob)
    case cancel(String)
}

struct PrototypeInFlightPlatformCall {
    let job: PrototypePlatformJob
    let action: PrototypeAction
    let eventData: JSONValue?
    /// The node whose action made the call, when one node owns it (the feedback log's `nodeId`).
    var nodeId: String?
    /// The host chose the result, by queuing it or by setting what the module answers (#4049).
    var simulated = false
}
