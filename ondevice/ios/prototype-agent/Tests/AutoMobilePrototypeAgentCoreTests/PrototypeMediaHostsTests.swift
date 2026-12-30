@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Video belongs to the agent and to an app made from a prototype (#4078, #4052): an app that shows saved
/// prototypes, as ProtoViewer does on Android, takes its modules from `systemModules`, which has no player
/// unless it is given one.
@MainActor
final class PrototypeMediaHostsTests: XCTestCase {
    private final class Quiet: PrototypeLinkOpener, PrototypeSettingsURLOpener, PrototypeConnectivitySource {
        var appSettingsURL: URL? { nil }
        var notificationSettingsURL: URL? { nil }
        func openExternally(_: URL) async -> Bool { false }
        func presentInApp(_: URL) -> Bool { false }
        func open(_: URL) async -> Bool { false }
        func start(_: @escaping @MainActor @Sendable (PrototypeConnectivityReading) -> Void) {}
        func stop() {}
    }

    func testAnAppThatShowsSavedPrototypesHasNoVideo() {
        let quiet = Quiet()
        let registry = PrototypePlatformRegistry.systemModules(
            clipboard: FakePrototypeClipboard(), connectivity: quiet, links: quiet, settings: quiet
        )
        XCTAssertNil(registry.modules["media"])
        XCTAssertEqual(registry.capabilities.filter { $0.contains("media") }, [])
    }

    func testAnAppMadeFromAPrototypePlaysTheFilesItCarries() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("own-media-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        let clip = Data([0, 0, 0, 24] + Array("ftypmp42".utf8))
        let hash = PrototypeBundle.sha256(clip)
        try FileManager.default.createDirectory(
            at: folder.appendingPathComponent("media"), withIntermediateDirectories: true
        )
        try clip.write(to: folder.appendingPathComponent("media/\(hash).mp4"))
        let entry = #"{"id":"clip","file":"media/\#(hash).mp4","sha256":"\#(hash)","mediaType":"video/mp4"}"#
        try Data(#"{"formatVersion":2,"specFile":"spec.json","assets":[],"fonts":[],"media":[\#(entry)]}"#.utf8)
            .write(to: folder.appendingPathComponent("manifest.json"))
        try Data(#"{"id":"clips","window":{"placement":{"type":"fullscreen"}},"root":{"type":"text","text":"Clips"}}"#.utf8)
            .write(to: folder.appendingPathComponent("spec.json"))
        let library = PrototypeMediaLibrary()
        let launch = PrototypeViewerLayoutLoader(
            reader: PrototypeViewerLayoutReader(), fallback: PrototypeViewerSpecLoader(
                reader: PrototypeViewerFileReader(), locations: []
            ), registrar: NoImages(), library: library
        ).load(directory: folder)
        XCTAssertTrue(launch.fromSavedLayout, String(describing: launch.content))
        XCTAssertEqual(launch.problems.map(\.description), [])
        // The end of a session forgets the uploads, not the app's own files.
        library.clear()
        let found = try XCTUnwrap(library.find("clip"))
        XCTAssertEqual(try Data(contentsOf: found.url), clip)
        let upload = PrototypeMediaFile(url: URL(fileURLWithPath: "/upload.mp4"), mimeType: "video/mp4")
        library.put("clip", upload)
        XCTAssertEqual(library.find("clip"), upload)
    }

    private struct NoImages: PrototypeAssetRegistering {
        func registerImage(id _: String, data _: Data) -> Bool { false }
        func registerFont(id _: String, data _: Data) -> String? { nil }
    }
}
