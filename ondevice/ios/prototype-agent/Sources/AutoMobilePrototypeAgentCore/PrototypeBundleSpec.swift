import Foundation

struct PrototypeBundleReferences {
    var images: [PrototypeBundleID] = []
    var fonts: [PrototypeBundleID] = []
    var media: [PrototypeBundleID] = []

    init(_ bytes: Data) throws {
        let json = try PrototypeBundleJSON(bytes, code: .specInvalidJSON, path: "spec.json", valueFailure: .specInvalid)
        if PrototypeCustomShaders.uses(json.value.objectFields ?? [:]) {
            throw PrototypeBundleFailure(.customShadersUnsupported, "spec.json")
        }
        let context: PrototypeContractValidator
        do {
            // The format takes the largest runtime budget; the runtime that opens it applies its own.
            context = try PrototypeLimits.withLargeBudget {
                let context = try PrototypeContractValidator.inspect(data: json.data).1
                _ = try JSONDecoder().decode(PrototypeSpec.self, from: json.data)
                return context
            }
        } catch { throw PrototypeBundleFailure(.specInvalid, "spec.json") }
        // SavedLayout's collectors combine fonts/images, use canonically comparing Set<String>,
        // and visit the renderer's expanded repeat tree. Transport needs separate exact IDs and
        // authored templates even when a repeat currently has no rows. Keep the same asset slots
        // while visiting the validated authored tree, never opaque data or unused components.
        guard let root = json.value.objectFields?["root"] else { return }
        collect(root, path: "$.root", keys: json.objectKeys)
        func shareAssets(_ value: JSONValue) -> [PrototypeBundleID] {
            switch value {
            case let .array(array): return array.flatMap(shareAssets)
            case let .object(fields):
                if fields.count == 1, fields["value"] != nil { return [] }
                var found: [PrototypeBundleID] = []
                if fields["type"] == .string("platform"), fields["call"] == .string("share.open") {
                    for name in ["images", "files"] {
                        if case let .array(entries)? = fields["args"]?.objectFields?[name]?.objectFields?["value"] {
                            found += entries
                                .compactMap { entry in
                                    (entry.stringValue ?? entry.objectFields?["asset"]?.stringValue)
                                        .map(PrototypeBundleID.init)
                                }
                        }
                    }
                }
                for (key, child) in fields
                    where !["payload", "repeat", "data", "state"].contains(key) { found += shareAssets(child) }
                return found
            default: return []
            }
        }
        images += shareAssets(json.value)
        for action in context.actions where action.value["type"]?.stringValue == "request" {
            uploadAssets(action.value["body"])
        }
        players(json.value, order: json.objectKeys["$.media.players"] ?? [])
        var imageIDs = Set<PrototypeBundleID>()
        var mediaIDs = Set<PrototypeBundleID>()
        media = media.filter { mediaIDs.insert($0).inserted }
        var fontIDs = Set<PrototypeBundleID>()
        images = images.filter { imageIDs.insert($0).inserted }
        fonts = fonts.filter { fontIDs.insert($0).inserted }
    }

    private mutating func uploadAssets(_ value: JSONValue?) {
        guard let body = value?.objectFields else { return }
        image(body["file"]?.objectFields?["asset"])
        for part in PrototypeStrictBindings.array(body["multipart"]) {
            image(part.objectFields?["file"]?.objectFields?["asset"])
        }
    }

    /// A `media:` id is minted on the device and a placeholder is a template (#14192): neither is an
    /// asset the bundle carries.
    private static func supplied(_ id: String) -> Bool {
        !PrototypeMediaItems.isMediaId(id) && id.range(of: #"\{[^{}]+\}"#, options: .regularExpression) == nil
    }

    /// A media source's `asset`; a `url`, a `sample` or a `data` pointer names no file.
    private mutating func source(_ value: JSONValue?) {
        if let id = value?.objectFields?["asset"]?.stringValue, Self.supplied(id) {
            media.append(PrototypeBundleID(id))
        }
    }

    /// `media.players`: each player's `source`, or its `queue`'s items in `/data`.
    private mutating func players(_ spec: JSONValue, order: [String]) {
        guard let fields = spec.objectFields, let players = fields["media"]?.objectFields?["players"]?.objectFields
        else { return }
        for id in order {
            guard let player = players[id]?.objectFields else { continue }
            source(player["source"])
            guard let queue = player["queue"]?.stringValue, let pointer = PrototypeDataWrite.pointer(ofPath: queue),
                  case let .array(items)? = PrototypeDataPointer
                  .resolve(fields["data"]?.objectFields, pointer: pointer)
            else { continue }
            for item in items {
                source(item.objectFields?["source"])
                image(item.objectFields?["artwork"])
            }
        }
    }

    private mutating func image(_ value: JSONValue?) {
        if let id = value?.stringValue {
            if Self.supplied(id) { images.append(PrototypeBundleID(id)) }
        } else if let fields = value?.objectFields {
            image(fields["light"])
            image(fields["dark"])
        }
    }

    private mutating func font(_ style: JSONValue?) {
        if let id = style?.objectFields?["fontFamily"]?.objectFields?["asset"]?.stringValue {
            fonts.append(PrototypeBundleID(id))
        }
    }

    private mutating func collect(_ node: JSONValue, path: String, keys: [String: [String]]) {
        guard let fields = node.objectFields else { return }
        switch fields["type"]?.stringValue {
        case "image":
            image(fields["asset"])
            image(fields["placeholder"]?.objectFields?["asset"])
            image(fields["error"]?.objectFields?["asset"])
        case "videoPlayer":
            image(fields["poster"])
            source(fields["source"])
            for caption in PrototypeStrictBindings.array(fields["captions"]) {
                source(caption.objectFields?["source"])
            }
        default: break
        }
        if let id = PrototypeMapMarkerAssets.asset(fields) { images.append(PrototypeBundleID(id)) }
        if case let .array(items) = fields["items"] { for item in items { image(item.objectFields?["image"]) } }
        font(fields["style"])
        if case let .array(entries) = fields["styleWhen"] { for entry in entries { font(entry.objectFields?["style"]) }
        }
        if case let .array(spans) = fields["spans"] { for span in spans { font(span.objectFields?["style"]) } }
        if let accessory = PrototypeBottomAccessory.drawn(fields) {
            collect(accessory, path: "\(path).ios.bottomAccessory", keys: keys)
        }
        for key in keys[path] ?? [] {
            if key == "child", let child = fields[key] { collect(child, path: "\(path).child", keys: keys) }
            if key == "children", case let .array(children) = fields[key] {
                for (index, child) in children.enumerated() {
                    collect(
                        child,
                        path: "\(path).children.\(index)",
                        keys: keys
                    )
                }
            }
            if key == "screens", let screens = fields[key]?.objectFields {
                for name in keys["\(path).screens"] ?? [] {
                    if let screen = screens[name] { collect(screen, path: "\(path).screens.\(name)", keys: keys) }
                }
            }
        }
    }
}
