@testable import AutoMobilePrototypeAgentCore
import CryptoKit
import Foundation
import XCTest

/// Replays the chunked media cases Kotlin's `PrototypeMediaUploadReceiverTest` and the host replay, over
/// real files.
final class PrototypeMediaUploadReceiverTests: XCTestCase {
    private var directory = URL(fileURLWithPath: "/")

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("simee-media-\(UUID().uuidString)")
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: directory) }

    private func json(_ path: String) throws -> [String: Any] {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent(path)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func cases(_ key: String) throws -> [[String: Any]] {
        let found = try XCTUnwrap(json("test/fixtures/prototype-media-transport/cases.json")[key] as? [[String: Any]])
        XCTAssertFalse(found.isEmpty)
        return found
    }

    private func hex(_ digits: String) -> Data {
        let digits = Array(digits)
        return Data(stride(from: 0, to: digits.count, by: 2).compactMap {
            UInt8(String(digits[$0 ... $0 + 1]), radix: 16)
        })
    }

    private func text(_ value: [String: Any], _ key: String) throws -> String {
        try XCTUnwrap(value[key] as? String, key)
    }

    private func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private func files() -> [String] {
        ((try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []).sorted()
    }

    private func receiver(_ limits: PrototypeMediaUploadLimits = .init()) -> PrototypeMediaUploadReceiver {
        PrototypeMediaUploadReceiver(directory: directory, limits: limits)
    }

    private func begin(_ id: String, _ data: Data, _ mimeType: String = "video/mp4") -> PrototypeMediaUploadRequest {
        .begin(id: id, mimeType: mimeType, size: data.count, sha256: sha256(data))
    }

    private func chunk(_ id: String, _ offset: Int, _ data: Data) -> PrototypeMediaUploadRequest {
        .chunk(id: id, offset: offset, base64: data.base64EncodedString())
    }

    /// The first refusal of `requests`, sent in order until one is refused.
    private func send(
        _ requests: [PrototypeMediaUploadRequest], to receiver: PrototypeMediaUploadReceiver
    ) async -> PrototypeMediaRefusal? {
        for request in requests {
            if let refused = await receiver.answer(request) { return refused.code }
        }
        return nil
    }

    private func upload(
        _ id: String, _ data: Data, to receiver: PrototypeMediaUploadReceiver
    ) async -> PrototypeMediaRefusal? {
        await send([begin(id, data), chunk(id, 0, data), .commit(id: id, file: nil)], to: receiver)
    }

    /// An MP4's first bytes and more, 36 bytes together.
    private let mp4 = Data([0, 0, 0, 0x18]) + Data("ftypisom".utf8) + Data(repeating: 7, count: 24)

    func testTheVocabularyAndLimitsAreTheContracts() throws {
        let codes = try json("test/fixtures/prototype-media-transport/cases.json")["rejectionCodes"] as? [String]
        XCTAssertEqual(PrototypeMediaRefusal.allCases.map(\.rawValue), codes)
        let media = try XCTUnwrap(json("schemas/prototype-asset-contract.json")["media"] as? [String: Any])
        let limits = PrototypeMediaUploadLimits()
        XCTAssertEqual(media["limits"] as? [String: Int], [
            "MAX_PROTOTYPE_MEDIA_ASSET_BYTES": limits.assetBytes,
            "MAX_PROTOTYPE_VTT_ASSET_BYTES": limits.captionBytes,
            "MAX_PROTOTYPE_MEDIA_ASSET_COUNT": limits.count,
            "MAX_PROTOTYPE_MEDIA_ASSET_TOTAL_BYTES": limits.totalBytes,
            "MAX_PROTOTYPE_MEDIA_CHUNK_BYTES": limits.chunkBytes,
        ])
        XCTAssertEqual(Set(media["mimeTypes"] as? [String] ?? []), PrototypeMediaSignature.mimeTypes)
    }

    func testSharedSignatureCases() throws {
        for value in try cases("signatures") {
            let head = try Array(hex(text(value, "hex")).prefix(PrototypeMediaSignature.headBytes))
            let matches = try PrototypeMediaSignature.matches(text(value, "mimeType"), head)
            XCTAssertEqual(matches, value["matches"] as? Bool, "\(value["name"] ?? "")")
        }
    }

    func testSharedBeginCases() async throws {
        for var value in try cases("begins") {
            let name = "\(value["name"] ?? "")"
            value["type"] = nil
            let request = try XCTUnwrap(
                PrototypeMediaUploadRequest(type: "put_prototype_asset_begin", message: value), name
            )
            let refused = await receiver().answer(request)
            XCTAssertEqual(refused?.code.rawValue, value["problem"] as? String, name)
        }
    }

    func testSharedStreamCasesLeaveNoPartialFileOnRefusal() async throws {
        for value in try cases("streams") {
            let name = "\(value["name"] ?? "")"
            let content = try hex(text(value, "contentHex"))
            let target = receiver()
            let start = try PrototypeMediaUploadRequest.begin(
                id: "a", mimeType: text(value, "mimeType"), size: content.count,
                sha256: value["sha256"] as? String ?? sha256(content)
            )
            let chunks = try XCTUnwrap(value["chunks"] as? [[String: Any]]).map {
                try chunk("a", XCTUnwrap($0["offset"] as? Int), hex(text($0, "hex")))
            }
            let refused = await send([start] + chunks + [.commit(id: "a", file: nil)], to: target)
            XCTAssertEqual(refused?.rawValue ?? "stored", value["expect"] as? String, name)
            let stored = await target.lookup("a")
            if refused == nil {
                let found = await target.url("a")
                XCTAssertEqual(try Data(contentsOf: XCTUnwrap(found)), content, name)
                XCTAssertEqual(files(), [stored?.fileName], name)
            } else {
                XCTAssertNil(stored, name)
                XCTAssertEqual(files(), [], name)
                let after = await target.answer(.commit(id: "a", file: nil))
                XCTAssertEqual(after?.code, .unknownUpload, name)
            }
            await target.clear()
        }
    }

    func testAFileLeftByTheHostIsCheckedByTheSameRules() async throws {
        let target = receiver(.init(chunkBytes: 16))
        func commit(_ data: Data, declaring declared: Data, as name: String = "ab-1.incoming") async throws
            -> PrototypeMediaRefusal?
        {
            _ = await target.answer(begin("clip", declared))
            try data.write(to: directory.appendingPathComponent(name))
            return await send([.commit(id: "clip", file: name)], to: target)
        }
        let taken = try await commit(mp4, declaring: mp4)
        XCTAssertNil(taken)
        let stored = await target.lookup("clip")
        XCTAssertEqual(files(), [stored?.fileName])
        var wrong = mp4
        wrong[30] = 8
        let refusals: [(Data, PrototypeMediaRefusal)] = [
            (wrong, .sha256Mismatch), (mp4 + [1], .overflow), (mp4.prefix(20), .truncated),
            (Data(repeating: 1, count: 36), .contentMismatch),
        ]
        for (left, code) in refusals {
            let refused = try await commit(left, declaring: mp4)
            XCTAssertEqual(refused, code)
            XCTAssertEqual(files(), [stored?.fileName], "the stored file stays, the refused one goes: \(code)")
        }
    }

    func testACommitTakesOnlyAFileInTheMediaFolder() async throws {
        let target = receiver()
        let outside = directory.deletingLastPathComponent().appendingPathComponent("\(UUID().uuidString).incoming")
        try mp4.write(to: outside)
        defer { try? FileManager.default.removeItem(at: outside) }
        for name in [
            "../\(outside.lastPathComponent)", outside.path, ".incoming", "a/b.incoming", "clip.mp4", "gone.incoming",
        ] {
            let refused = await send([begin("clip", mp4), .commit(id: "clip", file: name)], to: target)
            XCTAssertEqual(refused, .storageFailure, name)
            XCTAssertEqual(files(), [], name)
        }
        // A link is taken away, not followed.
        _ = await target.answer(begin("clip", mp4))
        try FileManager.default.createSymbolicLink(
            at: directory.appendingPathComponent("link.incoming"), withDestinationURL: outside
        )
        let linked = await target.answer(.commit(id: "clip", file: "link.incoming"))
        XCTAssertEqual(linked?.code, .storageFailure)
        XCTAssertEqual(files(), [])
        XCTAssertEqual(try Data(contentsOf: outside), mp4)
        // Chunks and a file are one too many.
        _ = await send([begin("clip", mp4), chunk("clip", 0, mp4)], to: target)
        try mp4.write(to: directory.appendingPathComponent("both.incoming"))
        let both = await target.answer(.commit(id: "clip", file: "both.incoming"))
        XCTAssertEqual(both?.code, .offsetMismatch)
        XCTAssertEqual(files(), [])
    }

    func testAFullStoreRefusesWithoutEvicting() async {
        let target = receiver(.init(count: 2, totalBytes: 100))
        for id in ["a", "b", "a"] {
            let refused = await upload(id, mp4, to: target)
            XCTAssertNil(refused, "\(id): a replacement is not counted twice")
        }
        let third = await target.answer(begin("c", mp4.prefix(1)))
        XCTAssertEqual(third?.code, .countLimit)
        let larger = await target.answer(begin("a", mp4 + Data(repeating: 1, count: 40)))
        XCTAssertEqual(larger?.code, .totalLimit)
        XCTAssertEqual(files().count, 2)
        for id in ["a", "b"] {
            let kept = await target.lookup(id)
            XCTAssertEqual(kept?.byteCount, 36)
        }
    }

    func testUnfinishedUploadsAreCountedAndAReplacementReservesTheLarger() async {
        let target = receiver(.init(totalBytes: 50))
        let first = await upload("a", mp4, to: target)
        XCTAssertNil(first)
        let old = await target.lookup("a")
        let started = await send([begin("a", mp4.prefix(16)), chunk("a", 0, mp4.prefix(16))], to: target)
        XCTAssertNil(started)
        let other = await target.answer(begin("b", mp4.prefix(16)))
        XCTAssertEqual(other?.code, .totalLimit)
        let during = await target.lookup("a")
        XCTAssertEqual(during, old, "the old file stays until the new one commits")
        await target.abortAll()
        XCTAssertEqual(files(), [old?.fileName])
        await target.clear()
        XCTAssertEqual(files(), [])
    }

    func testChunksOverTheLimitAndBadBase64DropTheUpload() async {
        let target = receiver(.init(chunkBytes: 12))
        let refusals: [(String, PrototypeMediaRefusal)] = [
            (String(repeating: "A", count: 17), .chunkTooLarge), ("!!!!", .invalidBase64),
            (mp4.prefix(13).base64EncodedString(), .chunkTooLarge),
        ]
        for (base64, code) in refusals {
            let refused = await send([begin("a", mp4), .chunk(id: "a", offset: 0, base64: base64)], to: target)
            XCTAssertEqual(refused, code)
            XCTAssertEqual(files(), [])
        }
    }

    func testAFolderThatCannotBeMadeIsAStorageFailure() async throws {
        try Data().write(to: directory)
        let refused = await receiver().answer(begin("a", mp4))
        XCTAssertEqual(refused?.code, .storageFailure)
    }

    func testARequestWithAFieldThatIsNoLengthIsMalformed() {
        func request(_ size: Any) -> PrototypeMediaUploadRequest? {
            .init(type: "put_prototype_asset_begin", message: [
                "id": "a", "mimeType": "video/mp4", "size": size, "sha256": "",
            ])
        }
        XCTAssertNotNil(request(36))
        for size in [true, 1.5, 1e300, "36", NSNull()] as [Any] { XCTAssertNil(request(size), "\(size)") }
        let file = PrototypeMediaUploadRequest(type: "put_prototype_asset_commit", message: ["id": "a", "file": 1])
        XCTAssertNil(file)
        XCTAssertTrue(Set(PrototypeMediaUploadRequest.types).isSubset(of: PrototypeAgentProtocol.capabilities))
    }
}
