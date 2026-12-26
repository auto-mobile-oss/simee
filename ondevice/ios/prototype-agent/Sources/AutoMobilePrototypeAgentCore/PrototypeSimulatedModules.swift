import Foundation

/// A module the host can simulate events of (#4049). One that keeps state holds the simulated values,
/// over the device's own, until told otherwise or another show.
@MainActor
protocol PrototypeSimulatedModule: PrototypePlatformModule {
    /// Whether what the module shows and answers now came from the host.
    var simulating: Bool { get }
    /// Why `event`, one of this module's, can't be simulated with its data. Asked before `simulate`.
    func refusal(_ event: PlatformEvent) -> String?
    /// The data the simulated `event` carries, as a real one would; nil delivers no event.
    func delivered(_ event: PlatformEvent) -> JSONValue?
    func clearSimulation()
}

extension PrototypeSimulatedModule {
    var simulating: Bool { false }
    func refusal(_ event: PlatformEvent) -> String? {
        event.data.objectFields?.isEmpty == true ? nil : "\(event.event) carries no data"
    }

    func delivered(_ event: PlatformEvent) -> JSONValue? { event.data }
    func clearSimulation() {}
}

/// One presentation's view of a status module (`battery`, `power`, `audio`, `connectivity`). The
/// readings come from the shared `module`; a simulated change shows in this presentation alone and
/// holds, over later readings, until one with no data goes back to the device's own.
@MainActor
final class PrototypeStatusSession: PrototypeSimulatedModule {
    let name: String
    let capability: String
    let supportsSimulation = true
    private let module: any PrototypePlatformModule
    private let changed: String
    private var override = DeviceStatusOverride(platform: "ios")
    private var following: Task<Void, Never>?
    /// What the last event carried, so that a reading that settles late doesn't repeat it.
    private var lastEvent: JSONValue?
    private var subscribers: [Int: AsyncStream<PlatformEvent>.Continuation] = [:]
    private var nextSubscriber = 0

    init(_ module: any PrototypePlatformModule) {
        self.module = module
        name = module.name
        capability = module.capability
        changed = "\(module.name).changed"
    }

    var simulating: Bool { override.mode == .fake }

    /// The shared source starts on the first read, not when the module is registered.
    var state: [String: JSONValue] {
        let reading = module.state
        return simulating ? override.shown ?? reading : reading
    }

    var events: AsyncStream<PlatformEvent> {
        follow()
        let (stream, continuation) = AsyncStream.makeStream(
            of: PlatformEvent.self, bufferingPolicy: .bufferingNewest(8)
        )
        let id = nextSubscriber
        nextSubscriber += 1
        subscribers[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.subscribers[id] = nil }
        }
        return stream
    }

    func availability() -> PlatformAvailability { module.availability() }
    func call(_ call: PlatformCall) async -> PlatformCallResult { await module.call(call) }

    func refusal(_ event: PlatformEvent) -> String? {
        guard event.event == changed, let values = event.data.objectFields, !values.isEmpty else { return nil }
        do { _ = try seeded(values) }
        catch { return PrototypePlatformSimulation.message(error) }
        return nil
    }

    func simulate(_ event: PlatformEvent) -> Bool {
        guard event.event == changed, let values = event.data.objectFields else { return false }
        if values.isEmpty { clearSimulation() }
        else {
            guard let next = try? seeded(values) else { return false }
            override = next
        }
        lastEvent = .object(state)
        return true
    }

    func delivered(_: PlatformEvent) -> JSONValue? { .object(state) }
    func clearSimulation() {
        override = DeviceStatusOverride(platform: "ios")
        lastEvent = nil
    }

    /// The source belongs to the shared module, which other presentations may still use.
    func stop() {
        following?.cancel()
        following = nil
        subscribers.values.forEach { $0.finish() }
        subscribers = [:]
        clearSimulation()
    }

    /// The simulated values with `values` over them, or over the device's when there are none yet.
    private func seeded(_ values: [String: JSONValue]) throws -> DeviceStatusOverride {
        var next = override
        if !simulating {
            next.reading(module.state)
            next.mode(.fake)
        }
        try next.seed(module: name, values)
        return next
    }

    private func follow() {
        guard following == nil else { return }
        let stream = module.events
        following = Task { [weak self] in
            for await event in stream {
                guard !Task.isCancelled else { return }
                self?.receive(event)
            }
        }
    }

    private func receive(_ event: PlatformEvent) {
        guard !simulating else { return }
        if event.event == changed {
            guard event.data != lastEvent else { return }
            lastEvent = event.data
        }
        subscribers.values.forEach { $0.yield(event) }
    }
}

extension PrototypeStatusSession: PrototypePlatformReportModeSource {
    var platformReportMode: PrototypePlatformReport.Mode? {
        simulating ? .simulated : (module as? any PrototypePlatformReportModeSource)?.platformReportMode
    }
}

extension PrototypeLocationFix {
    private static let keys = [
        "accuracyM", "altitudeM", "approximate", "bearingDeg", "latitude", "longitude", "speedMps", "timestampMs",
    ]

    /// A host's fix, checked as the device's is; what it leaves out gets an ordinary value.
    init(simulated data: JSONValue, now: Int) throws {
        func refuse(_ why: String) -> Error { PrototypeSimulationRefusal(message: why) }
        let fields = data.objectFields ?? [:]
        let unknown = fields.keys.filter { !Self.keys.contains($0) }.sorted()
        guard unknown.isEmpty else {
            throw refuse(
                "location.updated has no \(unknown.joined(separator: ", ")); it takes \(Self.keys.joined(separator: ", "))"
            )
        }
        func number(_ key: String) throws -> Double? {
            guard let value = fields[key] else { return nil }
            guard let number = value.numberValue else { throw refuse("\(key) must be a number") }
            return number
        }
        guard let latitude = try number("latitude"), let longitude = try number("longitude") else {
            throw refuse("a simulated location needs latitude and longitude")
        }
        let approximate = fields["approximate"]
        guard approximate == nil || approximate?.boolValue != nil else {
            throw refuse("approximate must be true or false")
        }
        try self.init(
            latitude: latitude, longitude: longitude, accuracyM: number("accuracyM") ?? 5,
            altitudeM: number("altitudeM"), speedMps: number("speedMps"), bearingDeg: number("bearingDeg"),
            timestampMs: number("timestampMs") ?? Double(now), approximate: approximate?.boolValue ?? false
        )
        guard valid else { throw refuse("a value of the simulated location is out of range") }
    }
}

struct PrototypeSimulationRefusal: Error { let message: String }

extension PrototypeSensorsModule: PrototypeSimulatedModule {
    var supportsSimulation: Bool { true }
    /// A shake carries nothing, so there is nothing to set but the event itself.
    func simulate(_ event: PlatformEvent) -> Bool { event.event == "sensors.shake" }
}

extension PrototypeBiometricModule: PrototypeSimulatedModule {
    var supportsSimulation: Bool { true }
    /// A face or finger that didn't match; the outcome of the whole prompt is queued for its call.
    func simulate(_ event: PlatformEvent) -> Bool { event.event == "biometric.attemptFailed" }
}

// These only answer calls, whose outcomes the host can queue.
public extension PrototypeHapticsModule { var supportsSimulation: Bool { true } }
public extension PrototypeSoundModule { var supportsSimulation: Bool { true } }
public extension PrototypeClipboardModule { var supportsSimulation: Bool { true } }
extension PrototypeLinksModule { var supportsSimulation: Bool { true } }
extension PrototypeSettingsModule { var supportsSimulation: Bool { true } }
extension PrototypePermissionsModule { var supportsSimulation: Bool { true } }
extension PrototypeWebViewModule { var supportsSimulation: Bool { true } }
