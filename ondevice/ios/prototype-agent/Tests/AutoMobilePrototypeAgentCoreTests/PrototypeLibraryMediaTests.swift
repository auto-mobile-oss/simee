@testable import AutoMobilePrototypeAgentCore
import Foundation
import XCTest

/// The library keeps a prototype's media and a spec over the renderer's 1 MiB through import, load
/// and export (#4054).
final class PrototypeLibraryMediaTests: XCTestCase {
    private struct NoImages: ImageHeaderProbe {
        func dimensions(_: Data) throws -> PrototypeLibraryImageSize { throw CocoaError(.fileReadCorruptFile) }
    }

    private let clip = Data([0, 0, 0, 0x18]) + Data("ftypisom".utf8) + Data(repeating: 7, count: 40)
    /// Larger than `PrototypeLimits.maxSpecBytes`.
    private let spec = Data((
        #"{"id":"reel","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},"# +
            #""data":{"note":""# + String(repeating: "n", count: 1_100_000) + #""},"# +
            #""root":{"type":"videoPlayer","id":"player","source":{"asset":"clip"}}}"#
    ).utf8)
    private var folder = URL(fileURLWithPath: "/")

    override func setUpWithError() throws {
        folder = FileManager.default.temporaryDirectory.appendingPathComponent("simee-library-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws { try FileManager.default.removeItem(at: folder) }

    private func store() throws -> PrototypeLibraryStore {
        let capabilities = try PrototypeBundleCapabilities.required(spec)
        return try PrototypeLibraryStore(
            root: folder.appendingPathComponent("library"), storageRoot: folder.appendingPathComponent("storage"),
            supportedCapabilities: Set(AutoMobilePrototypeCapabilities.supported).union(capabilities)
        )
    }

    private func archive() throws -> Data {
        let asset = PrototypeBundleAsset(mediaType: "video/mp4", bytes: clip)
        return try PrototypeBundle.export(.init(
            spec: spec, assets: { _ in nil }, fonts: { _ in nil }, media: { $0 == "clip" ? asset : nil }
        ))
    }

    func testMediaAndALargeSpecSurviveImportLoadAndExport() throws {
        XCTAssertGreaterThan(spec.count, PrototypeLimits.maxSpecBytes)
        let bytes = try archive()
        let entry = try PrototypeLibraryImporter(store: store(), imageProbe: NoImages()).importData(bytes, source: .file)
        // A second store reads what the first one wrote.
        let loaded = try store().load(entry.libraryId)
        XCTAssertEqual(loaded.spec, spec)
        XCTAssertEqual(loaded.bundle.media[PrototypeBundleID("clip")]?.bytes, clip)
        XCTAssertTrue(loaded.assets.images.isEmpty)
        let export = try PrototypeLibraryExporter(store: store(), temporaryRoot: folder.appendingPathComponent("exports"))
            .export(entry.libraryId)
        XCTAssertEqual(try Data(contentsOf: export.url), bytes)
    }

    func testTheSavedLayoutIsVersion2AndReportsAChangedMediaFile() throws {
        let entry = try PrototypeLibraryImporter(store: store(), imageProbe: NoImages())
            .importData(archive(), source: .file)
        let directory = folder.appendingPathComponent("library/\(entry.libraryId)")
        let manifestURL = directory.appendingPathComponent(PrototypeSavedLayout.manifestName)
        let manifest = try JSONDecoder().decode([String: JSONValue].self, from: Data(contentsOf: manifestURL))
        XCTAssertEqual(manifest["formatVersion"], .number(2))

        let hash = PrototypeBundle.sha256(clip)
        try Data("other".utf8).write(to: directory.appendingPathComponent("media/\(hash).mp4"))
        guard case let .loaded(saved) = PrototypeSavedLayoutReader().load(directory: directory)
        else { return XCTFail("a changed asset is a problem, not a corrupt layout") }
        XCTAssertEqual(saved.problems.map(\.kind), [.hashMismatch])
        XCTAssertThrowsError(try store().load(entry.libraryId))

        // Without its media list the same manifest is not a version 2 one.
        var plain = manifest
        plain["media"] = nil
        try JSONEncoder().encode(plain).write(to: manifestURL)
        guard case .corrupt = PrototypeSavedLayoutReader().load(directory: directory)
        else { return XCTFail("version 2 needs media") }
    }

    func testTheRenderersBudgetStaysOneMebibyte() throws {
        XCTAssertEqual(PrototypeLimits.maxSpecBytes, 1_048_576)
        XCTAssertEqual(PrototypeLimits.withLargeBudget { PrototypeLimits.maxSpecBytes }, PrototypeBundle.maxSpecBytes)
        XCTAssertThrowsError(try PrototypeSpecStrictValidator.validate(data: spec, library: true))
    }
}
