@testable import AutoMobilePrototypeAgentCore
import Foundation
import XCTest

/// The bundle import corpus and fuzz corpus this reader shares with Rust and Kotlin
/// (`ondevice/test/fixtures/prototype-bundle`): the same verdict, code and path for every case.
final class PrototypeBundleCorpusTests: XCTestCase {
    private struct Corpus: Decodable {
        let caps: [String: Int]?
        let errorCodes: [String]?
        let cases: [Case]
    }

    private struct Case: Decodable {
        let name: String
        let expect: String
        let code: String?
        let path: String?
        let bundleBase64: Data?
        let recipe: Recipe?
        let exportInputs: Export?

        func archive() throws -> Data { try recipe?.archive() ?? XCTUnwrap(bundleBase64) }
    }

    /// A large case's stored zip, as `scripts/bundle-media-corpus.py` describes it.
    private struct Recipe: Decodable {
        struct Entry: Decodable {
            let name: String
            let crc32: Int
            let headBase64: Data
            let fill: UInt8
            let size: Int
            let tailBase64: Data
        }

        let entries: [Entry]

        func archive() -> Data {
            func little(_ value: Int, _ width: Int) -> Data {
                Data((0 ..< width).map { UInt8(truncatingIfNeeded: value >> (8 * $0)) })
            }
            var local = Data()
            var central = Data()
            for entry in entries {
                let name = Data(entry.name.utf8)
                let sizes = little(entry.crc32, 4) + little(entry.size, 4) + little(entry.size, 4)
                let head = little(20, 2) + Data(count: 6) + little(0x21, 2) + sizes + little(name.count, 2) + Data(count: 2)
                central += little(0x0201_4B50, 4) + little(20, 2) + head + Data(count: 10) + little(local.count, 4) + name
                local += little(0x0403_4B50, 4) + head + name + entry.headBase64
                local += Data(repeating: entry.fill, count: entry.size - entry.headBase64.count - entry.tailBase64.count)
                local += entry.tailBase64
            }
            let count = little(entries.count, 2)
            let offset = local.count
            local += central
            local += little(0x0605_4B50, 4) + Data(count: 4) + count + count + little(central.count, 4)
            return local + little(offset, 4) + Data(count: 2)
        }
    }

    private struct Export: Decodable {
        struct Asset: Decodable {
            let id: String
            let mediaType: String
            let base64: Data
        }

        let specBase64: Data
        let assets: [Asset]
        let fonts: [Asset]
        let media: [Asset]?

        var input: PrototypeBundleExportInput {
            func lookup(_ list: [Asset]) -> (String) -> PrototypeBundleAsset? {
                { id in
                    list.first { Data($0.id.utf8) == Data(id.utf8) }
                        .map { PrototypeBundleAsset(mediaType: $0.mediaType, bytes: $0.base64) }
                }
            }
            return .init(spec: specBase64, assets: lookup(assets), fonts: lookup(fonts), media: lookup(media ?? []))
        }
    }

    private func corpus(_ name: String) throws -> Corpus {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("test/fixtures/prototype-bundle/\(name)")
        return try JSONDecoder().decode(Corpus.self, from: Data(contentsOf: url))
    }

    private func check(_ cases: [Case]) throws {
        XCTAssertFalse(cases.isEmpty)
        for fixture in cases {
            do {
                _ = try PrototypeBundle.read(fixture.archive())
                XCTAssertEqual(fixture.expect, "accept", fixture.name)
            } catch let error as PrototypeBundleFailure {
                XCTAssertEqual(fixture.expect, "reject", "\(fixture.name): \(error)")
                XCTAssertEqual(error.code.rawValue, fixture.code, fixture.name)
                XCTAssertEqual(error.path.map { Data($0.utf8) }, fixture.path.map { Data($0.utf8) }, fixture.name)
            }
        }
    }

    func testReaderMatchesEveryCorpusVerdict() throws { try check(corpus("corpus.json").cases) }

    func testReaderMatchesEveryFuzzVerdict() throws { try check(corpus("fuzz-corpus.json").cases) }

    func testExportWritesTheGoldenBytes() throws {
        let golden = try corpus("corpus.json").cases.filter { $0.exportInputs != nil }
        XCTAssertGreaterThanOrEqual(golden.count, 6)
        for fixture in golden {
            let input = try XCTUnwrap(fixture.exportInputs).input
            XCTAssertEqual(try PrototypeBundle.export(input), fixture.bundleBase64, fixture.name)
        }
    }

    func testTheCorpusStatesTheLimitsAndCodesThisReaderHas() throws {
        let corpus = try corpus("corpus.json")
        XCTAssertEqual(corpus.errorCodes, PrototypeBundleCode.allCases.map(\.rawValue))
        XCTAssertEqual(corpus.caps, [
            "entries": PrototypeBundle.maxEntries,
            "plainEntries": PrototypeBundle.maxPlainEntries,
            "mediaEntries": PrototypeBundle.maxMediaEntries,
            "spec": PrototypeBundle.maxSpecBytes,
            "manifest": PrototypeBundle.maxManifestBytes,
            "mediaFile": PrototypeMediaFiles.cap("video/mp4"),
            "captions": PrototypeMediaFiles.cap("text/vtt"),
            "mediaTotal": PrototypeBundle.maxMediaTotalBytes,
            "expanded": PrototypeBundle.maxExpandedBytes,
            "compressed": PrototypeBundle.maxCompressedBytes,
            "ratio": PrototypeBundle.maxRatio,
        ])
    }

    /// The media limits are the live upload's, which Kotlin reads from the asset contract.
    func testMediaLimitsAreTheUploadContracts() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("schemas/prototype-asset-contract.json")
        let contract = try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: url))
        let media = contract.objectFields?["media"]?.objectFields
        let limits = media?["limits"]?.objectFields
        XCTAssertEqual(limits?["MAX_PROTOTYPE_MEDIA_ASSET_BYTES"], .number(Double(PrototypeMediaFiles.maxBytes)))
        XCTAssertEqual(limits?["MAX_PROTOTYPE_VTT_ASSET_BYTES"], .number(Double(PrototypeMediaFiles.maxCaptionBytes)))
        XCTAssertEqual(limits?["MAX_PROTOTYPE_MEDIA_ASSET_COUNT"], .number(Double(PrototypeMediaFiles.maxCount)))
        XCTAssertEqual(
            limits?["MAX_PROTOTYPE_MEDIA_ASSET_TOTAL_BYTES"], .number(Double(PrototypeMediaFiles.maxTotalBytes))
        )
        let types = PrototypeStrictBindings.array(media?["mimeTypes"]).compactMap(\.stringValue)
        XCTAssertEqual(Set(types), Set(PrototypeMediaFiles.extensions.keys))
    }
}
