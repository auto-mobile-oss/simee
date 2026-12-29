import Foundation

/// Device media items (#14192): an `image` `asset`, or a tab item `image`, of the form
/// `{data: "/pointer"}` names a device media item held in `/data`. The spec-language gate
/// `prototype_platform_media_items_v1` covers it; it is not a platform module.
enum PrototypeMediaItems {
    static let capability = "prototype_platform_media_items_v1"
    /// Ids the device mints for its own media items; a host asset id may not start with it.
    static let idPrefix = "media:"

    static func isMediaId(_ id: String) -> Bool { id.hasPrefix(idPrefix) }

    /// Whether a node's `asset` (image) or any `items[].image` binds a data pointer.
    static func usedBy(_ node: [String: JSONValue]) -> Bool {
        func bound(_ value: JSONValue?) -> Bool { value?.objectFields?["data"] != nil }
        if node["type"] == .string("image"), bound(node["asset"]) { return true }
        guard case let .array(items)? = node["items"] else { return false }
        return items.contains { bound($0.objectFields?["image"]) }
    }

    /// Replaces each binding of `node` with the item id its pointer names in `data` (#4055). A pointer
    /// to anything else keeps its binding, which draws the placeholder: only the device mints these ids,
    /// so an uploaded asset's id does not stand for one.
    static func resolve(_ node: inout [String: JSONValue], data: [String: JSONValue]?) {
        guard usedBy(node) else { return }
        func itemId(_ value: JSONValue?) -> JSONValue? {
            guard let pointer = value?.objectFields?["data"]?.stringValue,
                  let id = PrototypeDataPointer.resolve(data, pointer: pointer)?.stringValue, isMediaId(id)
            else { return nil }
            return .string(id)
        }
        if node["type"] == .string("image"), let id = itemId(node["asset"]) { node["asset"] = id }
        guard case let .array(items)? = node["items"] else { return }
        node["items"] = .array(items.map { item in
            guard case var .object(fields) = item, let id = itemId(fields["image"]) else { return item }
            fields["image"] = id
            return .object(fields)
        })
    }
}
