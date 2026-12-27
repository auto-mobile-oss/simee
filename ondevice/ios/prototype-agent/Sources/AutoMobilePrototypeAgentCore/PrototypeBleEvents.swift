import Foundation

/// Bluetooth UUIDs as `ble.*` calls and simulated peripherals write them (#4095).
enum PrototypeBleUuid {
    private static let base = "-0000-1000-8000-00805f9b34fb"

    static func valid(_ text: String) -> Bool { PrototypeContractValidator.matches("bleUuid", text) }

    /// One spelling per UUID: `180d` for a 16-bit one, else all 128 bits, in lower case.
    static func canonical(_ text: String) -> String {
        let lower = text.lowercased()
        let full = switch lower.count {
        case 4: "0000\(lower)\(base)"
        case 8: "\(lower)\(base)"
        default: lower
        }
        return full.hasPrefix("0000") && full.hasSuffix(base) ? String(full.dropFirst(4).prefix(4)) : full
    }
}

struct PrototypeBleCharacteristic {
    let uuid: String
    let properties: [String]
    let value: [UInt8]
}

struct PrototypeBleService {
    let uuid: String
    let characteristics: [PrototypeBleCharacteristic]
}

struct PrototypeBlePeripheral {
    let id: String
    let name: String
    let rssi: Int
    let connectable: Bool
    let services: [PrototypeBleService]
}

/// What a host's `ble.*` event asks for, once its data has been read.
enum PrototypeBleEvent {
    /// `{}`: back to the device's own Bluetooth.
    case clear
    case adapter(state: String?, peripherals: [PrototypeBlePeripheral]?)
    case notification(device: String, characteristic: String, value: [UInt8])
    case lost(device: String)
}

/// Reads a host's simulated `ble.*` events (#4095). `PrototypeBleEvents.kt` and the host's `ble.rs`
/// are its twins: all three replay `ble/events.json` and refuse with the same words.
enum PrototypeBleEvents {
    private static let properties = ["read", "write", "write_no_response", "notify", "indicate"]
    private static let states: Set<String> = ["on", "off", "unauthorized"]
    private static let maxID = 64
    private static let maxNameBytes = 29
    private static let defaultRSSI = -60

    static func limit(_ name: String) -> Int { PrototypeContractValidator.limit("MAX_PROTOTYPE_BLE_\(name)") }

    /// Throws `PrototypeSimulationRefusal` for data the event does not take.
    static func read(_ event: String, _ value: JSONValue) throws -> PrototypeBleEvent {
        let data = value.objectFields ?? [:]
        switch event {
        case "ble.adapter": return try adapter(data)
        case "ble.notification":
            try check(data, event, takes: ["characteristic", "device", "value"])
            return try .notification(
                device: id(data["device"], "device"),
                characteristic: uuid(data["characteristic"], "characteristic"),
                value: bytes(data["value"], "value")
            )
        case "ble.connection":
            try check(data, event, takes: ["connection", "device"])
            let device = try id(data["device"], "device")
            guard data["connection"] == .string("disconnected") else {
                throw refuse("connection must be disconnected")
            }
            return .lost(device: device)
        default: throw refuse("\(event) can't be simulated")
        }
    }

    private static func adapter(_ data: [String: JSONValue]) throws -> PrototypeBleEvent {
        if data.isEmpty { return .clear }
        try check(data, "ble.adapter", takes: ["peripherals", "state"])
        let state = data["state"]?.stringValue
        guard data["state"] == nil || state.map(states.contains) == true else {
            throw refuse("state must be on, off or unauthorized")
        }
        var seen: Set<String> = []
        let peripherals = try data["peripherals"].map {
            try items($0, "peripherals", most: limit("PERIPHERALS")) { try peripheral($0, $1, &seen) }
        }
        return .adapter(state: state, peripherals: peripherals)
    }

    private static func peripheral(
        _ value: JSONValue, _ path: String, _ seen: inout Set<String>
    )
        throws -> PrototypeBlePeripheral
    {
        let fields = try object(value, path)
        try check(fields, path, takes: ["connectable", "id", "name", "rssi", "services"])
        let id = try Self.id(fields["id"], "\(path).id")
        guard seen.insert(id).inserted else { throw refuse("\(path).id is given twice") }
        guard let name = fields["name"]?.stringValue, (1 ... maxNameBytes).contains(name.utf8.count) else {
            throw refuse("\(path).name must be 1 to \(maxNameBytes) bytes")
        }
        let rssi = fields["rssi"]?.numberValue
        guard fields["rssi"] == nil || rssi.map({ $0.rounded() == $0 && (-127 ... 20).contains($0) }) == true else {
            throw refuse("\(path).rssi must be a whole number from -127 to 20")
        }
        let connectable = fields["connectable"]?.boolValue
        guard fields["connectable"] == nil || connectable != nil else {
            throw refuse("\(path).connectable must be true or false")
        }
        var services: Set<String> = []
        var characteristics: Set<String> = []
        return try PrototypeBlePeripheral(
            id: id, name: name, rssi: rssi.map { Int($0) } ?? defaultRSSI, connectable: connectable ?? true,
            services: fields["services"].map {
                try items($0, "\(path).services", most: limit("SERVICES")) {
                    try service($0, $1, &services, &characteristics)
                }
            } ?? []
        )
    }

    private static func service(
        _ value: JSONValue, _ path: String, _ services: inout Set<String>, _ characteristics: inout Set<String>
    )
        throws -> PrototypeBleService
    {
        let fields = try object(value, path)
        try check(fields, path, takes: ["characteristics", "uuid"])
        let uuid = try Self.uuid(fields["uuid"], "\(path).uuid")
        guard services.insert(uuid).inserted else { throw refuse("\(path).uuid is given twice") }
        return try PrototypeBleService(
            uuid: uuid,
            characteristics: fields["characteristics"].map {
                try items($0, "\(path).characteristics", most: limit("CHARACTERISTICS")) {
                    try characteristic($0, $1, &characteristics)
                }
            } ?? []
        )
    }

    private static func characteristic(
        _ value: JSONValue, _ path: String, _ seen: inout Set<String>
    )
        throws -> PrototypeBleCharacteristic
    {
        let fields = try object(value, path)
        try check(fields, path, takes: ["properties", "uuid", "value"])
        let uuid = try Self.uuid(fields["uuid"], "\(path).uuid")
        guard seen.insert(uuid).inserted else { throw refuse("\(path).uuid is given twice") }
        var named: [JSONValue] = []
        if case let .array(values)? = fields["properties"] { named = values }
        let known = named.compactMap(\.stringValue).filter(properties.contains)
        guard !named.isEmpty, known.count == named.count else {
            throw refuse("\(path).properties must name some of \(properties.joined(separator: ", "))")
        }
        return try PrototypeBleCharacteristic(
            uuid: uuid, properties: properties.filter(known.contains),
            value: fields["value"] == nil ? [] : bytes(fields["value"], "\(path).value")
        )
    }

    private static func id(_ value: JSONValue?, _ path: String) throws -> String {
        guard let text = value?.stringValue, (1 ... maxID).contains(text.utf16.count) else {
            throw refuse("\(path) must be 1 to \(maxID) characters")
        }
        return text
    }

    private static func uuid(_ value: JSONValue?, _ path: String) throws -> String {
        guard let text = value?.stringValue, PrototypeBleUuid.valid(text) else {
            throw refuse("\(path) must be a UUID of 4 or 8 hex digits, or 8-4-4-4-12")
        }
        return PrototypeBleUuid.canonical(text)
    }

    private static func bytes(_ value: JSONValue?, _ path: String) throws -> [UInt8] {
        guard let value, case let .success(bytes) = PrototypeBleCodecs.encode("hex", value) else {
            throw refuse("\(path) must be hex, at most \(PrototypeBleCodecs.maxValueBytes) bytes")
        }
        return bytes
    }

    private static func items<T>(
        _ value: JSONValue, _ path: String, most: Int, _ read: (JSONValue, String) throws -> T
    )
        throws -> [T]
    {
        guard case let .array(list) = value, list.count <= most else {
            throw refuse("\(path) must be a list of at most \(most)")
        }
        return try list.enumerated().map { try read($1, "\(path)[\($0)]") }
    }

    private static func object(_ value: JSONValue, _ path: String) throws -> [String: JSONValue] {
        guard let fields = value.objectFields else { throw refuse("\(path) must be an object") }
        return fields
    }

    private static func check(_ fields: [String: JSONValue], _ path: String, takes known: [String]) throws {
        let unknown = fields.keys.filter { !known.contains($0) }.sorted()
        guard unknown.isEmpty else {
            throw refuse(
                "\(path) has no \(unknown.joined(separator: ", ")); it takes \(known.joined(separator: ", "))"
            )
        }
    }

    private static func refuse(_ why: String) -> Error { PrototypeSimulationRefusal(message: why) }
}
