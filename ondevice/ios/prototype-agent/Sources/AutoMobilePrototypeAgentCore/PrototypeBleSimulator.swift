import Foundation

/// The Bluetooth Low Energy peripherals a host describes to one prototype (#4095): what a scan finds,
/// what the `ble.*` calls answer, and `/platform/ble`. No radio, clock or task: the platform module
/// around it waits out a scan and delivers the events. `PrototypeBleSimulator.kt` is its twin, and both
/// replay `ble/simulator.json`.
struct PrototypeBleSimulator {
    private struct Key: Hashable {
        let device: String
        let characteristic: String
    }

    private struct Refused: Error {
        let code: PlatformErrorCode
        let reason: String
    }

    private var adapter: String?
    private var peripherals: [PrototypeBlePeripheral] = []
    private var values: [Key: [UInt8]] = [:]
    private var connected: Set<String> = []
    private var subscriptions: [Key: String] = [:]
    private var scans: Set<Int> = []
    private var nextScan = 0
    private var connection = "disconnected"
    private var device = ""

    /// Whether a host described an adapter; until then the module answers for the device's own.
    var simulating: Bool { adapter != nil }

    /// `/platform/ble`.
    var state: [String: JSONValue] {
        [
            "state": .string(adapter ?? "unsupported"),
            "scanning": .bool(!scans.isEmpty),
            "connection": .string(connection),
            "device": .string(device),
            "connected": .number(Double(connected.count)),
        ]
    }

    /// Takes a host's event, or throws `PrototypeSimulationRefusal` and changes nothing. Returns the
    /// data to deliver, or nil when the prototype would not hear of it: `{}`, or a notification nothing
    /// subscribed to, which still sets the value a read returns.
    mutating func simulate(_ event: String, _ data: JSONValue) throws -> JSONValue? {
        switch try PrototypeBleEvents.read(event, data) {
        case .clear:
            clear()
            return nil
        case let .adapter(state, peripherals):
            return describe(state ?? "on", peripherals)
        case let .notification(device, characteristic, value):
            return try notify(device, characteristic, value)
        case let .lost(device):
            _ = try simulated(device)
            guard connected.contains(device) else {
                throw PrototypeSimulationRefusal(message: "\(device) is not connected")
            }
            disconnect(device)
            return Self.unlinked(device)
        }
    }

    /// Forgets everything the host described, and every link and subscription with it.
    mutating func clear() {
        let scan = nextScan
        self = PrototypeBleSimulator()
        // An old scan's end must not end one that starts later.
        nextScan = scan
    }

    /// A scan has started: `scanning` holds until `endScan` is given the number this returns.
    mutating func beginScan() -> Int {
        defer { nextScan += 1 }
        scans.insert(nextScan)
        return nextScan
    }

    mutating func endScan(_ scan: Int) { scans.remove(scan) }

    /// Answers `ble.<name>`; a scan answers at once with what it would have found.
    mutating func call(_ name: String, _ args: [String: JSONValue]) -> PlatformCallResult {
        do { return try .success(answer(name, args)) }
        catch let refused as Refused { return .failure(refused.code, refused.reason) }
        catch { return .failure(.platformError, String(describing: error)) }
    }

    private mutating func answer(_ name: String, _ args: [String: JSONValue]) throws -> JSONValue {
        switch adapter {
        case nil: throw Refused(code: .unavailable, reason: "hardware_unavailable")
        case "off": throw Refused(code: .unavailable, reason: "adapter_off")
        case "unauthorized": throw Refused(code: .permissionDenied, reason: "bluetooth_unauthorized")
        default: break
        }
        switch name {
        case "scan": return scan(args)
        case "connect": return try connect(Self.text(args, "device"))
        case "disconnect":
            let device = Self.text(args, "device")
            if connected.contains(device) { disconnect(device) }
            return Self.unlinked(device)
        case "read": return try read(args)
        case "write": return try write(args)
        case "subscribe": return try subscribe(args)
        case "unsubscribe":
            let target = try self.target(args)
            subscriptions[target.key] = nil
            return target.json
        default: throw Refused(code: .unsupported, reason: "Unknown ble call")
        }
    }

    private mutating func describe(_ next: String, _ described: [PrototypeBlePeripheral]?) -> JSONValue {
        if let described {
            dropLinks()
            device = ""
            peripherals = described
            values = [:]
            for one in described {
                for characteristic in one.services.flatMap(\.characteristics) {
                    values[Key(device: one.id, characteristic: characteristic.uuid)] = characteristic.value
                }
            }
        }
        if next != "on" { dropLinks() }
        adapter = next
        return .object(["state": .string(next)])
    }

    private mutating func dropLinks() {
        connected = []
        subscriptions = [:]
        connection = "disconnected"
    }

    private mutating func notify(_ id: String, _ characteristic: String, _ value: [UInt8]) throws -> JSONValue? {
        let services = try simulated(id).services
        guard let service = services.first(where: { $0.characteristics.contains { $0.uuid == characteristic } }) else {
            throw PrototypeSimulationRefusal(message: "\(id) has no characteristic \(characteristic)")
        }
        let key = Key(device: id, characteristic: characteristic)
        values[key] = value
        guard let codec = subscriptions[key] else { return nil }
        var fields: [String: JSONValue] = [
            "device": .string(id), "service": .string(service.uuid), "characteristic": .string(characteristic),
        ]
        switch PrototypeBleCodecs.decode(codec, value) {
        case let .success(decoded): fields["value"] = decoded
        case let .failure(failure): fields["error"] = .string("decode_\(failure.rawValue)")
        }
        return .object(fields)
    }

    private func simulated(_ id: String) throws -> PrototypeBlePeripheral {
        guard adapter != nil else {
            throw PrototypeSimulationRefusal(
                message: "no simulated Bluetooth adapter: send ble.adapter with peripherals first"
            )
        }
        guard let found = peripherals.first(where: { $0.id == id }) else {
            throw PrototypeSimulationRefusal(message: "no simulated peripheral \(id)")
        }
        return found
    }

    private func scan(_ args: [String: JSONValue]) -> JSONValue {
        var services: Set<String>?
        if case let .array(wanted)? = args["services"] {
            services = Set(wanted.compactMap(\.stringValue).map(PrototypeBleUuid.canonical))
        }
        // By bytes, as Kotlin compares: Swift's own prefix takes canonically equivalent text.
        let prefix = Array(Self.text(args, "namePrefix").utf8)
        let found = peripherals.enumerated().filter { _, one in
            one.name.utf8.starts(with: prefix)
                && (services.map { wanted in one.services.contains { wanted.contains($0.uuid) } } ?? true)
        }
        return .array(found.sorted { ($1.element.rssi, $0.offset) < ($0.element.rssi, $1.offset) }.map { _, one in
            .object([
                "id": .string(one.id), "name": .string(one.name), "rssi": .number(Double(one.rssi)),
                "connectable": .bool(one.connectable), "services": .array(one.services.map { .string($0.uuid) }),
            ])
        })
    }

    private mutating func connect(_ id: String) throws -> JSONValue {
        let found = peripherals.first { $0.id == id }
        if !connected.contains(id) {
            var refused: String?
            if found == nil { refused = "device_not_found" }
            else if found?.connectable == false { refused = "connection_failed" }
            else if connected.count >= PrototypeBleEvents.limit("CONNECTIONS") { refused = "too_many_connections" }
            device = id
            connection = refused == nil ? "connected" : "failed"
            if let refused { throw Refused(code: .unavailable, reason: refused) }
            connected.insert(id)
        }
        let services = (found?.services ?? []).map { service in
            JSONValue.object([
                "uuid": .string(service.uuid),
                "characteristics": .array(service.characteristics.map {
                    .object(["uuid": .string($0.uuid), "properties": .array($0.properties.map(JSONValue.string))])
                }),
            ])
        }
        return .object(["device": .string(id), "name": .string(found?.name ?? ""), "services": .array(services)])
    }

    private mutating func disconnect(_ id: String) {
        connected.remove(id)
        subscriptions = subscriptions.filter { $0.key.device != id }
        connection = "disconnected"
        device = id
    }

    private static func unlinked(_ id: String) -> JSONValue {
        .object(["device": .string(id), "connection": .string("disconnected")])
    }

    private struct Target {
        let key: Key
        let service: String
        let properties: [String]

        var json: JSONValue {
            .object([
                "device": .string(key.device), "service": .string(service),
                "characteristic": .string(key.characteristic),
            ])
        }
    }

    /// The characteristic a call names, on a connected device.
    private func target(_ args: [String: JSONValue]) throws -> Target {
        let id = Self.text(args, "device")
        guard connected.contains(id), let device = peripherals.first(where: { $0.id == id }) else {
            throw Refused(code: .unavailable, reason: "not_connected")
        }
        let named = PrototypeBleUuid.canonical(Self.text(args, "service"))
        guard let service = device.services.first(where: { $0.uuid == named }) else {
            throw Refused(code: .invalidArgs, reason: "service_not_found")
        }
        let uuid = PrototypeBleUuid.canonical(Self.text(args, "characteristic"))
        guard let characteristic = service.characteristics.first(where: { $0.uuid == uuid }) else {
            throw Refused(code: .invalidArgs, reason: "characteristic_not_found")
        }
        return Target(
            key: Key(device: id, characteristic: uuid), service: service.uuid, properties: characteristic.properties
        )
    }

    private func read(_ args: [String: JSONValue]) throws -> JSONValue {
        let target = try self.target(args)
        guard target.properties.contains("read") else { throw Refused(code: .unsupported, reason: "not_readable") }
        switch PrototypeBleCodecs.decode(Self.text(args, "decode"), values[target.key] ?? []) {
        case let .success(value): return value
        case let .failure(failure): throw Refused(code: .platformError, reason: "decode_\(failure.rawValue)")
        }
    }

    private mutating func write(_ args: [String: JSONValue]) throws -> JSONValue {
        let target = try self.target(args)
        let acknowledged = args["withResponse"]?.boolValue ?? true
        guard target.properties.contains(acknowledged ? "write" : "write_no_response") else {
            throw Refused(code: .unsupported, reason: "not_writable")
        }
        switch PrototypeBleCodecs.encode(Self.text(args, "encode"), args["value"] ?? .null) {
        case let .success(bytes):
            values[target.key] = bytes
            return .object(["bytes": .number(Double(bytes.count))])
        case let .failure(failure): throw Refused(code: .invalidArgs, reason: "encode_\(failure.rawValue)")
        }
    }

    private mutating func subscribe(_ args: [String: JSONValue]) throws -> JSONValue {
        let target = try self.target(args)
        guard target.properties.contains("notify") || target.properties.contains("indicate") else {
            throw Refused(code: .unsupported, reason: "not_notifiable")
        }
        guard subscriptions[target.key] != nil || subscriptions.count < PrototypeBleEvents.limit("SUBSCRIPTIONS")
        else { throw Refused(code: .unavailable, reason: "too_many_subscriptions") }
        subscriptions[target.key] = Self.text(args, "decode")
        return target.json
    }

    private static func text(_ args: [String: JSONValue], _ key: String) -> String { args[key]?.stringValue ?? "" }
}
