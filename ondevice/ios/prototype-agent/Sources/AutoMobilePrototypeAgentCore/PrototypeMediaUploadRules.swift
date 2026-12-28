import CryptoKit
import Foundation

/// Why a media upload was refused; the raw value is the wire's `mediaCode`. The vocabulary Kotlin's
/// `PrototypeMediaRejection` and the host's `media_upload.rs` share.
enum PrototypeMediaRefusal: String, CaseIterable {
    case invalidId = "invalid_id"
    case unsupportedMimeType = "unsupported_mime_type"
    case empty
    case tooLarge = "too_large"
    case invalidSha256 = "invalid_sha256"
    case countLimit = "count_limit"
    case totalLimit = "total_limit"
    case unknownUpload = "unknown_upload"
    case offsetMismatch = "offset_mismatch"
    case emptyChunk = "empty_chunk"
    case chunkTooLarge = "chunk_too_large"
    case invalidBase64 = "invalid_base64"
    case overflow
    case truncated
    case sha256Mismatch = "sha256_mismatch"
    case contentMismatch = "content_mismatch"
    case notUTF8 = "not_utf8"
    case storageFailure = "storage_failure"
}

struct PrototypeMediaRefused: Error, Equatable {
    let code: PrototypeMediaRefusal
    let message: String

    init(_ code: PrototypeMediaRefusal, _ message: String) {
        self.code = code
        self.message = message
    }
}

/// The `media` limits of `schemas/prototype-asset-contract.json`; a test compares them.
struct PrototypeMediaUploadLimits {
    var assetBytes = 67_108_864
    var captionBytes = 262_144
    /// An image that becomes a device media item; other images don't come in chunks.
    var imageBytes = 33_554_432
    var count = 16
    var totalBytes = 134_217_728
    var chunkBytes = 1_048_576
    var idLength = 256

    /// The longest base64 text that can still decode to one chunk; a longer one is refused undecoded.
    var encodedChunkLength: Int { (chunkBytes + 2) / 3 * 4 }

    func bytes(_ mimeType: String) -> Int {
        if PrototypeMediaSignature.imageTypes.contains(mimeType) { return imageBytes }
        return mimeType == PrototypeMediaSignature.captions ? captionBytes : assetBytes
    }
}

/// What a file's first bytes say it is.
enum PrototypeMediaSignature {
    static let captions = "text/vtt"
    static let mimeTypes: Set<String> = ["video/mp4", "video/webm", "audio/mp4", "audio/mpeg", "audio/ogg", captions]
    static let imageTypes: Set<String> = ["image/png", "image/jpeg", "image/webp"]
    /// The bytes that decide every type; a shorter file is judged on all it has.
    static let headBytes = 16

    /// MP4 and M4A share the `ftyp` box.
    static func matches(_ mimeType: String, _ head: [UInt8]) -> Bool {
        switch mimeType {
        case "video/mp4", "audio/mp4": return head.dropFirst(4).starts(with: "ftyp".utf8)
        case "image/png": return head.starts(with: [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
        case "image/jpeg": return head.starts(with: [0xFF, 0xD8, 0xFF])
        case "image/webp": return head.starts(with: "RIFF".utf8) && head.dropFirst(8).starts(with: "WEBP".utf8)
        case "video/webm": return head.starts(with: [0x1A, 0x45, 0xDF, 0xA3])
        case "audio/mpeg":
            return head.starts(with: "ID3".utf8) || (head.count >= 2 && head[0] == 0xFF && head[1] & 0xE0 == 0xE0)
        case "audio/ogg": return head.starts(with: "OggS".utf8)
        case captions:
            let text = head.starts(with: [0xEF, 0xBB, 0xBF]) ? head.dropFirst(3) : head[...]
            guard text.starts(with: "WEBVTT".utf8) else { return false }
            return text.dropFirst(6).first.map { [0x09, 0x0A, 0x0D, 0x20].contains($0) } ?? true
        default: return false
        }
    }
}

/// A strict UTF-8 check whose characters may span chunks.
struct PrototypeUTF8Check {
    /// Continuation bytes still due, and the range the next one must be in.
    private var due = 0
    private var next: ClosedRange<UInt8> = 0x80 ... 0xBF

    var isComplete: Bool { due == 0 }

    mutating func accept(_ bytes: Data) -> Bool { bytes.allSatisfy { accept($0) } }

    private mutating func accept(_ byte: UInt8) -> Bool {
        let expected = next
        next = 0x80 ... 0xBF
        if due > 0 {
            due -= 1
            return expected.contains(byte)
        }
        switch byte {
        case 0x00 ... 0x7F: return true
        case 0xC2 ... 0xDF: due = 1
        case 0xE0 ... 0xEF:
            due = 2
            // No overlong forms, no surrogates.
            if byte == 0xE0 { next = 0xA0 ... 0xBF }
            if byte == 0xED { next = 0x80 ... 0x9F }
        case 0xF0 ... 0xF4:
            due = 3
            // No overlong forms, nothing past U+10FFFF.
            if byte == 0xF0 { next = 0x90 ... 0xBF }
            if byte == 0xF4 { next = 0x80 ... 0x8F }
        default: return false
        }
        return true
    }
}

/// The checks of one upload as its bytes arrive. It keeps none of them but the first few.
struct PrototypeMediaUploadCheck {
    let mimeType: String
    let size: Int
    private let sha256: String
    private(set) var received = 0
    private var head: [UInt8] = []
    private var signatureChecked = false
    private var digest = SHA256()
    private var utf8: PrototypeUTF8Check?

    /// The begin rules that need no store.
    init(
        id: String, mimeType: String, size: Int, sha256: String, item: Bool = false,
        limits: PrototypeMediaUploadLimits
    ) throws {
        if PrototypeMediaItems.isMediaId(id) {
            throw PrototypeMediaRefused(
                .invalidId, "Media asset ids cannot start with \(PrototypeMediaItems.idPrefix)."
            )
        }
        guard !id.isEmpty, id.utf16.count <= limits.idLength else {
            throw PrototypeMediaRefused(.invalidId, "Media asset id must be 1 to \(limits.idLength) characters.")
        }
        guard PrototypeMediaSignature.mimeTypes.contains(mimeType)
            || (item && PrototypeMediaSignature.imageTypes.contains(mimeType))
        else {
            throw PrototypeMediaRefused(.unsupportedMimeType, "Unsupported media MIME type.")
        }
        guard size > 0 else { throw PrototypeMediaRefused(.empty, "Media asset has no data.") }
        guard size <= limits.bytes(mimeType) else {
            throw PrototypeMediaRefused(
                .tooLarge, "Media asset is \(size) bytes; the limit for \(mimeType) is \(limits.bytes(mimeType))."
            )
        }
        guard sha256.utf8.count == 64,
              sha256.utf8.allSatisfy({ (0x30 ... 0x39).contains($0) || (0x61 ... 0x66).contains($0) })
        else { throw PrototypeMediaRefused(.invalidSha256, "sha256 must be 64 lowercase hex characters.") }
        self.mimeType = mimeType
        self.size = size
        self.sha256 = sha256
        if mimeType == PrototypeMediaSignature.captions { utf8 = PrototypeUTF8Check() }
    }

    /// Takes the next bytes, which start at `offset`, or refuses them before anything is written.
    mutating func take(_ bytes: Data, at offset: Int, chunkBytes: Int) throws {
        guard offset == received else {
            throw PrototypeMediaRefused(.offsetMismatch, "Chunk offset \(offset); expected \(received).")
        }
        guard !bytes.isEmpty else { throw PrototypeMediaRefused(.emptyChunk, "Chunk has no data.") }
        guard bytes.count <= chunkBytes else {
            throw PrototypeMediaRefused(.chunkTooLarge, "Chunk exceeds \(chunkBytes) bytes.")
        }
        guard bytes.count <= size - received else {
            throw PrototypeMediaRefused(.overflow, "Chunk runs past the declared \(size) bytes.")
        }
        head += bytes.prefix(PrototypeMediaSignature.headBytes - head.count)
        if head.count == PrototypeMediaSignature.headBytes { try checkSignature() }
        if utf8?.accept(bytes) == false { throw Self.notUTF8 }
        digest.update(data: bytes)
        received += bytes.count
    }

    /// Whether what arrived is what was declared.
    mutating func finish() throws {
        guard received == size else {
            throw PrototypeMediaRefused(.truncated, "Received \(received) of \(size) bytes.")
        }
        try checkSignature()
        if utf8?.isComplete == false { throw Self.notUTF8 }
        let actual = digest.finalize().map { String(format: "%02x", $0) }.joined()
        guard actual == sha256 else {
            throw PrototypeMediaRefused(.sha256Mismatch, "Media bytes do not match the declared sha256.")
        }
    }

    private mutating func checkSignature() throws {
        guard signatureChecked || PrototypeMediaSignature.matches(mimeType, head) else {
            throw PrototypeMediaRefused(.contentMismatch, "Media bytes are not \(mimeType).")
        }
        signatureChecked = true
    }

    private static let notUTF8 = PrototypeMediaRefused(.notUTF8, "WebVTT captions must be valid UTF-8.")
}
