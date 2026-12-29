import Foundation

/// A refused device media request; `code` is the reply's `mediaCode`.
struct PrototypeMediaItemRefusal: Error, Equatable {
    let code: String
    let message: String
}

/// The limits of Kotlin's `PrototypeMediaLimits`.
struct PrototypeDeviceMediaLimits {
    var items = 64
    var totalBytes = 512 * 1024 * 1024
    var kindBytes = ["image": 32 * 1024 * 1024, "video": 256 * 1024 * 1024, "audio": 32 * 1024 * 1024]
}

/// Where an item came from. Kotlin's store has `camera` and `library` too, which nothing here fills yet.
enum PrototypeMediaItemSource: String, Sendable {
    case injected, microphone
}

/// One device media item: what `/data` holds as an object, and the names of its files.
struct PrototypeMediaItem: Equatable, Sendable {
    let id: String
    let mimeType: String
    let byteCount: Int
    let name: String?
    let createdAt: String
    let facts: PrototypeMediaFacts
    let source: PrototypeMediaItemSource
    let fileName: String

    var kind: String { String(mimeType.prefix(while: { $0 != "/" })) }
    var thumbnailId: String? { facts.thumbnail == nil ? nil : id + PrototypeDeviceMedia.thumbnailSuffix }

    var json: JSONValue {
        var fields: [String: JSONValue] = [
            "asset": .string(id), "kind": .string(kind), "mimeType": .string(mimeType),
            "bytes": .number(Double(byteCount)), "source": .string(source.rawValue), "createdAt": .string(createdAt),
        ]
        if let width = facts.width { fields["width"] = .number(Double(width)) }
        if let height = facts.height { fields["height"] = .number(Double(height)) }
        if let duration = facts.durationMs { fields["durationMs"] = .number(Double(duration)) }
        if let name { fields["name"] = .string(name) }
        if let thumbnailId { fields["thumbnail"] = .string(thumbnailId) }
        return .object(fields)
    }
}

/// The device media items (#4055) of the shown prototype, by the rules of Kotlin's
/// `PrototypeDeviceMedia`: files a host put on the device and voice notes, under `media:` ids.
///
/// Items are not uploads. An upload becomes an item by leaving the upload receiver, so no cleanup of
/// uploads deletes one; an item goes when its prototype does, and a show of the same id keeps it.
@MainActor
final class PrototypeDeviceMedia {
    nonisolated static let thumbnailSuffix = "/thumb"
    private static let nameLength = 255

    /// `Library/Caches/automobile-prototype-media-items` in the app's container.
    static var appDirectory: URL {
        URL.cachesDirectory.appendingPathComponent("automobile-prototype-media-items", isDirectory: true)
    }

    private let directory: URL
    private let limits: PrototypeDeviceMediaLimits
    /// In the order they came.
    private(set) var items: [PrototypeMediaItem] = []

    init(directory: URL, limits: PrototypeDeviceMediaLimits = .init()) {
        self.directory = directory
        self.limits = limits
    }

    /// Moves `file` in as an item. The caller still owns `file` when this throws.
    func add(
        _ file: URL, mimeType: String, byteCount: Int, name: String?, facts: PrototypeMediaFacts,
        source: PrototypeMediaItemSource = .injected
    ) throws -> PrototypeMediaItem {
        let stem = UUID().uuidString.lowercased()
        let name = name.map { String($0.prefix(Self.nameLength)) }.flatMap { $0.isEmpty ? nil : $0 }
        let item = PrototypeMediaItem(
            id: PrototypeMediaItems.idPrefix + stem, mimeType: mimeType, byteCount: byteCount, name: name,
            createdAt: Date().ISO8601Format(.init(includingFractionalSeconds: true)), facts: facts, source: source, fileName: stem
        )
        guard let most = limits.kindBytes[item.kind] else {
            throw PrototypeMediaItemRefusal(code: "unsupported_mime_type", message: "\(mimeType) is no media item.")
        }
        guard byteCount <= most else {
            throw Self.limit("\(byteCount) bytes is over the \(item.kind) limit of \(most).")
        }
        guard items.count < limits.items else { throw Self.limit("At most \(limits.items) media items.") }
        guard items.reduce(byteCount, { $0 + $1.byteCount }) <= limits.totalBytes else {
            throw Self.limit("Media items may total \(limits.totalBytes) bytes.")
        }
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try facts.thumbnail?.write(to: thumbnail(item))
            try FileManager.default.moveItem(at: file, to: url(item))
        } catch {
            try? FileManager.default.removeItem(at: thumbnail(item))
            throw PrototypeMediaItemRefusal(
                code: "storage_failure", message: "Cannot store the item: \(error.localizedDescription)"
            )
        }
        items.append(item)
        return item
    }

    func lookup(_ id: String) -> PrototypeMediaItem? { items.first { $0.id == id } }

    /// The file of an item, or of its thumbnail.
    func file(_ id: String) -> URL? {
        if let item = lookup(id) { return url(item) }
        return items.first { $0.thumbnailId == id }.map(thumbnail)
    }

    /// The file an image node draws for `id`: a picture or a thumbnail, never a video.
    func picture(_ id: String) -> URL? {
        guard PrototypeMediaItems.isMediaId(id) else { return nil }
        if let item = lookup(id), item.kind != "image" { return nil }
        return file(id)
    }

    /// What a player opens for `id`: a video or audio item, never a picture or a thumbnail.
    func playable(_ id: String) -> PrototypeMediaFile? {
        guard let item = lookup(id), item.kind != "image" else { return nil }
        return PrototypeMediaFile(url: url(item), mimeType: item.mimeType)
    }

    func remove(_ ids: [String]) {
        for item in items where ids.contains(item.id) {
            try? FileManager.default.removeItem(at: url(item))
            try? FileManager.default.removeItem(at: thumbnail(item))
        }
        items.removeAll { ids.contains($0.id) }
    }

    /// Drops everything, what an earlier run of the app left too.
    func clear() {
        items = []
        try? FileManager.default.removeItem(at: directory)
    }

    /// The bytes of `file` from `offset`, at most one chunk, and the size of the whole file.
    nonisolated static func chunk(_ file: URL, at offset: Int, limit: Int) throws -> (bytes: Data, size: Int) {
        do {
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            let size = try Int(handle.seekToEnd())
            guard (0 ... size).contains(offset) else {
                throw PrototypeMediaItemRefusal(code: "offset_mismatch", message: "The item has \(size) bytes.")
            }
            try handle.seek(toOffset: UInt64(offset))
            return try (handle.read(upToCount: limit) ?? Data(), size)
        } catch let refusal as PrototypeMediaItemRefusal {
            throw refusal
        } catch {
            throw PrototypeMediaItemRefusal(
                code: "storage_failure", message: "Cannot read the item: \(error.localizedDescription)"
            )
        }
    }

    private func url(_ item: PrototypeMediaItem) -> URL { directory.appendingPathComponent(item.fileName) }

    private func thumbnail(_ item: PrototypeMediaItem) -> URL {
        directory.appendingPathComponent(item.fileName + "-thumb")
    }

    private static func limit(_ message: String) -> PrototypeMediaItemRefusal {
        PrototypeMediaItemRefusal(code: "media_limit", message: message)
    }
}

/// One of the four device media requests, read from a frame.
enum PrototypeMediaItemRequest: Equatable {
    case put(prototype: String, upload: String, name: String?)
    case list(prototype: String)
    case read(prototype: String, item: String, offset: Int)
    case remove(prototype: String, items: [String])

    static let types = [
        "put_prototype_media_item", "list_prototype_media", "read_prototype_media", "remove_prototype_media",
    ]

    var prototype: String {
        switch self {
        case let .put(id, _, _), let .list(id), let .read(id, _, _), let .remove(id, _): id
        }
    }

    /// `nil` when a field is missing or isn't what it should be.
    init?(type: String, message: [String: Any]) {
        guard let id = message["id"] as? String, !id.isEmpty else { return nil }
        switch type {
        case Self.types[0]:
            guard let upload = message["upload"] as? String else { return nil }
            self = .put(prototype: id, upload: upload, name: message["name"] as? String)
        case Self.types[1]: self = .list(prototype: id)
        case Self.types[2]:
            guard let item = message["item"] as? String,
                  let offset = PrototypeMediaUploadRequest.whole(message["offset"])
            else { return nil }
            self = .read(prototype: id, item: item, offset: offset)
        case Self.types[3]:
            guard let items = message["items"] as? [String] else { return nil }
            self = .remove(prototype: id, items: items)
        default: return nil
        }
    }
}
