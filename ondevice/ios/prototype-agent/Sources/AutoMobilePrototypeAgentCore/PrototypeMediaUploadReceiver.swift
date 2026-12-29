import Foundation

/// The device side of the chunked media upload (#4053), by the rules of Kotlin's
/// `PrototypeMediaUploadReceiver`: `begin {id, mimeType, size, sha256}`, contiguous `chunk {id, offset,
/// dataBase64}`, then `commit {id}`. Bytes go straight to a file, never collected in memory.
///
/// A host on the same Mac may leave the whole file in `directory` instead and name it in the commit; it
/// is taken over, then checked a chunk at a time by the same rules.
///
/// Any refused chunk or commit drops that upload and its partial file. Count and byte limits cover stored
/// and unfinished uploads together, and a full store refuses a begin, never evicting. Replacing an id
/// keeps the old file until the new one commits, and counts it once.
actor PrototypeMediaUploadReceiver {
    struct Stored: Equatable {
        let mimeType: String
        let byteCount: Int
        /// The receiver's own name for the file: an asset id never reaches the file system.
        let fileName: String
    }

    private struct Upload {
        var check: PrototypeMediaUploadCheck
        let fileName: String
        let file: FileHandle
    }

    /// What the name of a file left by the host ends with (`prototype_agent::LEFT_FILE`).
    static let leftSuffix = ".incoming"

    /// `Library/Caches/automobile-prototype-media` in the app's container (`prototype_agent::MEDIA_DIR`).
    static var appDirectory: URL {
        URL.cachesDirectory.appendingPathComponent("automobile-prototype-media", isDirectory: true)
    }

    private let directory: URL
    private let limits: PrototypeMediaUploadLimits
    private var stored: [String: Stored] = [:]
    private var uploads: [String: Upload] = [:]

    init(directory: URL, limits: PrototypeMediaUploadLimits = .init()) {
        self.directory = directory
        self.limits = limits
    }

    func lookup(_ id: String) -> Stored? { stored[id] }

    /// The stored file of `id`, for a player.
    func url(_ id: String) -> URL? { stored[id].map { url(file: $0.fileName) } }

    /// `url` with the type it was uploaded as: the file's own name has no extension to tell it by.
    func file(_ id: String) -> PrototypeMediaFile? {
        stored[id].map { PrototypeMediaFile(url: url(file: $0.fileName), mimeType: $0.mimeType) }
    }

    /// Hands the file of a stored upload to the caller, to become a device media item (#4055).
    func take(_ id: String) -> (info: Stored, file: URL)? {
        stored.removeValue(forKey: id).map { ($0, url(file: $0.fileName)) }
    }

    /// `item` uploads become device media items, so images are allowed too.
    func begin(id: String, mimeType: String, size: Int, sha256: String, item: Bool = false) throws {
        let check = try PrototypeMediaUploadCheck(
            id: id, mimeType: mimeType, size: size, sha256: sha256, item: item, limits: limits
        )
        // A new begin for an id restarts its upload.
        abort(id: id)
        try checkCapacity(id: id, size: size)
        let fileName = "media-\(UUID().uuidString)"
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try Data().write(to: partial(fileName), options: .withoutOverwriting)
            uploads[id] = try Upload(
                check: check, fileName: fileName, file: FileHandle(forWritingTo: partial(fileName))
            )
        } catch {
            try? FileManager.default.removeItem(at: partial(fileName))
            throw Self.storageFailure(error)
        }
    }

    /// Decodes `base64` only when it can fit one chunk.
    func chunk(id: String, offset: Int, base64: String) throws {
        try step(id) { upload in
            guard base64.utf8.count <= limits.encodedChunkLength else {
                throw PrototypeMediaRefused(.chunkTooLarge, "Chunk exceeds \(limits.chunkBytes) bytes.")
            }
            guard let bytes = Data(base64Encoded: base64) else {
                throw PrototypeMediaRefused(.invalidBase64, "Chunk is not valid base64.")
            }
            try upload.check.take(bytes, at: offset, chunkBytes: limits.chunkBytes)
            try upload.file.write(contentsOf: bytes)
        }
    }

    /// Stores the upload of `id`; `file` names what the host left in `directory` in place of chunks.
    func commit(id: String, file: String? = nil) throws {
        try step(id) { upload in
            if let file { try takeOver(file, &upload) }
            try upload.check.finish()
            try upload.file.close()
            try FileManager.default.moveItem(at: partial(upload.fileName), to: url(file: upload.fileName))
        }
        guard let upload = uploads.removeValue(forKey: id) else { return }
        let old = stored.updateValue(
            Stored(mimeType: upload.check.mimeType, byteCount: upload.check.size, fileName: upload.fileName), forKey: id
        )
        if let old { try? FileManager.default.removeItem(at: url(file: old.fileName)) }
    }

    /// Drops an unfinished upload and its partial file.
    func abort(id: String) {
        guard let upload = uploads.removeValue(forKey: id) else { return }
        try? upload.file.close()
        try? FileManager.default.removeItem(at: partial(upload.fileName))
    }

    /// Drops every unfinished upload: the host that sent them is gone.
    func abortAll() {
        for id in Array(uploads.keys) { abort(id: id) }
    }

    /// Drops everything, what an earlier run of the app left in `directory` too.
    func clear() {
        abortAll()
        stored = [:]
        try? FileManager.default.removeItem(at: directory)
    }

    /// Runs `body` on the upload of `id`. A failure drops the upload with its partial file.
    private func step(_ id: String, _ body: (inout Upload) throws -> Void) throws {
        guard var upload = uploads[id] else {
            throw PrototypeMediaRefused(.unknownUpload, "No media upload '\(id)' is in progress.")
        }
        do {
            try body(&upload)
            uploads[id] = upload
        } catch {
            abort(id: id)
            throw (error as? PrototypeMediaRefused) ?? Self.storageFailure(error)
        }
    }

    /// Puts the file the host left as `name` in the place of the empty partial one and reads it through
    /// the checks. From the move on it goes with the upload, whatever the checks say.
    private func takeOver(_ name: String, _ upload: inout Upload) throws {
        guard Self.isLeftName(name) else {
            throw PrototypeMediaRefused(.storageFailure, "The commit names no file left in the media folder.")
        }
        let left = directory.appendingPathComponent(name)
        guard upload.check.received == 0 else {
            try? FileManager.default.removeItem(at: left)
            throw PrototypeMediaRefused(.offsetMismatch, "The commit names a file, but chunks arrived too.")
        }
        let partial = partial(upload.fileName)
        try FileManager.default.removeItem(at: partial)
        try FileManager.default.moveItem(at: left, to: partial)
        // Of the entry itself: a link is not followed.
        let about = try FileManager.default.attributesOfItem(atPath: partial.path)
        guard about[.type] as? FileAttributeType == .typeRegular else {
            throw PrototypeMediaRefused(.storageFailure, "The commit names something that is not a file.")
        }
        let file = try FileHandle(forReadingFrom: partial)
        defer { try? file.close() }
        // Read to the end, so a file longer than was declared is an overflow.
        while try autoreleasepool(invoking: {
            guard let bytes = try file.read(upToCount: limits.chunkBytes), !bytes.isEmpty else { return false }
            try upload.check.take(bytes, at: upload.check.received, chunkBytes: limits.chunkBytes)
            return true
        }) {}
    }

    /// One path component of the host's making: letters, digits and dashes, then the suffix.
    private static func isLeftName(_ name: String) -> Bool {
        guard name.hasSuffix(leftSuffix), name.utf8.count <= 80 else { return false }
        let stem = name.dropLast(leftSuffix.count)
        return !stem.isEmpty && stem.utf8.allSatisfy {
            (0x30 ... 0x39).contains($0) || (0x41 ... 0x5A).contains($0) || (0x61 ... 0x7A).contains($0) || $0 == 0x2D
        }
    }

    /// A stored asset keeps its bytes until a replacement commits, so an id with an upload under way
    /// reserves the larger of the two, once: a failed replacement never leaves the store over its limits.
    private func checkCapacity(id: String, size: Int) throws {
        var reserved = stored.mapValues(\.byteCount)
        reserved.merge(uploads.mapValues(\.check.size)) { max($0, $1) }
        reserved[id] = max(reserved[id] ?? 0, size)
        guard reserved.count <= limits.count else {
            throw PrototypeMediaRefused(
                .countLimit, "At most \(limits.count) media assets; remove one before adding '\(id)'."
            )
        }
        let total = reserved.values.reduce(0, +)
        guard total <= limits.totalBytes else {
            throw PrototypeMediaRefused(
                .totalLimit, "Media assets would total \(total) bytes; the limit is \(limits.totalBytes)."
            )
        }
    }

    private func url(file name: String) -> URL { directory.appendingPathComponent(name) }

    private func partial(_ name: String) -> URL { directory.appendingPathComponent("\(name).part") }

    private static func storageFailure(_ error: any Error) -> PrototypeMediaRefused {
        PrototypeMediaRefused(.storageFailure, "Cannot store media: \(error.localizedDescription)")
    }
}

/// One of the four media requests, read from a frame.
enum PrototypeMediaUploadRequest: Equatable {
    case begin(id: String, mimeType: String, size: Int, sha256: String, item: Bool = false)
    case chunk(id: String, offset: Int, base64: String)
    case commit(id: String, file: String?)
    case abort(id: String)

    static let types = [
        "put_prototype_asset_begin", "put_prototype_asset_chunk", "put_prototype_asset_commit",
        "put_prototype_asset_abort",
    ]

    /// `nil` when a field is missing or isn't what it should be.
    init?(type: String, message: [String: Any]) {
        guard let id = message["id"] as? String else { return nil }
        switch type {
        case Self.types[0]:
            guard let mimeType = message["mimeType"] as? String, let size = Self.whole(message["size"]),
                  let sha256 = message["sha256"] as? String
            else { return nil }
            self = .begin(
                id: id, mimeType: mimeType, size: size, sha256: sha256, item: message["item"] as? Bool == true
            )
        case Self.types[1]:
            guard let offset = Self.whole(message["offset"]), let base64 = message["dataBase64"] as? String
            else { return nil }
            self = .chunk(id: id, offset: offset, base64: base64)
        case Self.types[2]:
            let file = message["file"]
            guard file == nil || file is String else { return nil }
            self = .commit(id: id, file: file as? String)
        case Self.types[3]: self = .abort(id: id)
        default: return nil
        }
    }

    /// A whole number that fits an `Int`; JSON's `true` is no number.
    static func whole(_ value: Any?) -> Int? {
        guard let number = value as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        return Int(exactly: number.doubleValue)
    }
}

extension PrototypeMediaUploadReceiver {
    /// Does what `request` asks; what comes back is why it was refused.
    func answer(_ request: PrototypeMediaUploadRequest) -> PrototypeMediaRefused? {
        do {
            switch request {
            case let .begin(id, mimeType, size, sha256, item):
                try begin(id: id, mimeType: mimeType, size: size, sha256: sha256, item: item)
            case let .chunk(id, offset, base64): try chunk(id: id, offset: offset, base64: base64)
            case let .commit(id, file): try commit(id: id, file: file)
            case let .abort(id): abort(id: id)
            }
            return nil
        } catch {
            return (error as? PrototypeMediaRefused)
                ?? PrototypeMediaRefused(.storageFailure, "Cannot store media: \(error.localizedDescription)")
        }
    }
}
