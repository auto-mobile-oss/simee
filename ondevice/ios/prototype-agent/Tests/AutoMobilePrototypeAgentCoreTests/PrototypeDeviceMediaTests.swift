@testable import AutoMobilePrototypeAgentCore
import AVFoundation
import CryptoKit
import ImageIO
import UniformTypeIdentifiers
import XCTest

/// A host's files as device media items (#4055): the upload, the store, the answered call and `/data`.
@MainActor
final class PrototypeDeviceMediaTests: XCTestCase {
    private var directory = URL(fileURLWithPath: "/")

    override func setUp() async throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("simee-items-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: directory) }

    private var itemDirectory: URL { directory.appendingPathComponent("items") }

    private func stored() -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: itemDirectory.path)) ?? []
    }

    private func file(_ data: Data = Data([1, 2, 3])) throws -> URL {
        let url = directory.appendingPathComponent(UUID().uuidString)
        try data.write(to: url)
        return url
    }

    private func media(_ limits: PrototypeDeviceMediaLimits = .init()) -> PrototypeDeviceMedia {
        PrototypeDeviceMedia(directory: itemDirectory, limits: limits)
    }

    @discardableResult
    private func add(
        _ media: PrototypeDeviceMedia, _ mimeType: String = "image/png",
        facts: PrototypeMediaFacts = .init(width: 2, height: 3, thumbnail: Data([9]))
    ) throws -> PrototypeMediaItem {
        try media.add(file(), mimeType: mimeType, byteCount: 3, name: "a", facts: facts)
    }

    private func refusal(_ body: () throws -> Void) -> String? {
        do { try body(); return nil } catch { return (error as? PrototypeMediaItemRefusal)?.code }
    }

    // MARK: Upload

    func testAnImageComesInChunksOnlyAsAnItemAndLeavesTheReceiverWhole() async throws {
        let png = Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) + Data(repeating: 3, count: 20)
        let sha256 = SHA256.hash(data: png).map { String(format: "%02x", $0) }.joined()
        let receiver = PrototypeMediaUploadReceiver(directory: directory.appendingPathComponent("uploads"))
        func begin(_ mimeType: String, item: Bool) async -> PrototypeMediaRefusal? {
            await receiver.answer(.begin(id: "up", mimeType: mimeType, size: png.count, sha256: sha256, item: item))?.code
        }
        let plain = await begin("image/png", item: false)
        XCTAssertEqual(plain, .unsupportedMimeType)
        let gif = await begin("image/gif", item: true)
        XCTAssertEqual(gif, .unsupportedMimeType)
        let webp = await begin("image/webp", item: true)
        XCTAssertNil(webp)
        let chunk = PrototypeMediaUploadRequest.chunk(id: "up", offset: 0, base64: png.base64EncodedString())
        let mismatch = await receiver.answer(chunk)
        XCTAssertEqual(mismatch?.code, .contentMismatch)

        let begun = await begin("image/png", item: true)
        XCTAssertNil(begun)
        _ = await receiver.answer(chunk)
        let early = await receiver.take("up")
        XCTAssertNil(early)
        _ = await receiver.answer(.commit(id: "up", file: nil))
        let found = await receiver.take("up")
        let taken = try XCTUnwrap(found)
        let again = await receiver.take("up")
        XCTAssertNil(again)
        let item = try media().add(
            taken.file, mimeType: taken.info.mimeType, byteCount: taken.info.byteCount, name: nil, facts: .init()
        )
        await receiver.clear()
        XCTAssertEqual(try Data(contentsOf: itemDirectory.appendingPathComponent(item.fileName)), png)
    }

    func testRequestsAreReadStrictly() {
        func read(_ type: String, _ fields: [String: Any]) -> PrototypeMediaItemRequest? {
            PrototypeMediaItemRequest(type: type, message: fields.merging(["id": "p"]) { mine, _ in mine })
        }
        XCTAssertEqual(
            read("put_prototype_media_item", ["upload": "up", "name": "n"]),
            .put(prototype: "p", upload: "up", name: "n")
        )
        XCTAssertEqual(
            read("read_prototype_media", ["item": "media:1", "offset": 7]),
            .read(prototype: "p", item: "media:1", offset: 7)
        )
        XCTAssertNil(read("read_prototype_media", ["item": "media:1", "offset": 0.5]))
        XCTAssertNil(read("remove_prototype_media", ["items": [1]]))
        XCTAssertNil(read("list_prototype_media", ["id": ""]))
        XCTAssertEqual(read("list_prototype_media", [:]), .list(prototype: "p"))
    }

    // MARK: Store

    func testAnItemSaysWhatItIsAndGoesWithItsThumbnail() throws {
        let media = media()
        let item = try add(media)
        XCTAssertTrue(item.id.hasPrefix("media:"))
        XCTAssertEqual(item.json, .object([
            "asset": .string(item.id), "kind": .string("image"), "mimeType": .string("image/png"),
            "width": .number(2), "height": .number(3), "bytes": .number(3), "name": .string("a"),
            "source": .string("injected"), "createdAt": .string(item.createdAt),
            "thumbnail": .string("\(item.id)/thumb"),
        ]))
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(media.file("\(item.id)/thumb"))), Data([9]))
        let whole = try PrototypeDeviceMedia.chunk(XCTUnwrap(media.file(item.id)), at: 1, limit: 1)
        XCTAssertEqual(whole.bytes, Data([2]))
        XCTAssertEqual(whole.size, 3)
        XCTAssertEqual(
            refusal { _ = try PrototypeDeviceMedia.chunk(XCTUnwrap(media.file(item.id)), at: 4, limit: 1) },
            "offset_mismatch"
        )
        media.remove([item.id])
        XCTAssertNil(media.file(item.id))
        XCTAssertEqual(stored(), [])
    }

    func testLimitsRefuseAndNeverEvict() throws {
        let media = media(.init(items: 2, totalBytes: 100, kindBytes: ["image": 3, "video": 2]))
        XCTAssertEqual(refusal { try add(media, "audio/ogg") }, "unsupported_mime_type")
        XCTAssertEqual(refusal { try add(media, "video/mp4") }, "media_limit")
        let first = try add(media)
        try add(media)
        XCTAssertEqual(refusal { try add(media) }, "media_limit")
        XCTAssertNotNil(media.lookup(first.id))
        let small = self.media(.init(totalBytes: 5))
        try add(small)
        XCTAssertEqual(refusal { try add(small) }, "media_limit")
    }

    func testOnlyPicturesAreDrawn() throws {
        let media = media()
        let video = try add(media, "video/mp4")
        XCTAssertNil(media.picture(video.id))
        XCTAssertNotNil(media.picture("\(video.id)/thumb"))
        XCTAssertNil(media.picture("hero"))
    }

    // MARK: Probe

    private func jpeg(_ width: Int, _ height: Int, orientation: Int) throws -> URL {
        let context = try XCTUnwrap(CGContext(
            data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
            space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)),
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
        ))
        // The stored picture's left half is red.
        context.setFillColor(CGColor(srgbRed: 0, green: 0, blue: 1, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        context.setFillColor(CGColor(srgbRed: 1, green: 0, blue: 0, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: width / 2, height: height))
        let data = NSMutableData()
        let out = try XCTUnwrap(CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil))
        try CGImageDestinationAddImage(
            out, XCTUnwrap(context.makeImage()), [kCGImagePropertyOrientation: orientation] as CFDictionary
        )
        XCTAssertTrue(CGImageDestinationFinalize(out))
        return try file(data as Data)
    }

    /// The red and blue of one pixel, counted from the top left.
    private func redAndBlue(_ image: CGImage, _ x: Int, _ y: Int) throws -> (red: UInt8, blue: UInt8) {
        var pixels = [UInt8](repeating: 0, count: image.width * image.height * 4)
        try pixels.withUnsafeMutableBytes { bytes in
            let context = try XCTUnwrap(CGContext(
                data: bytes.baseAddress, width: image.width, height: image.height, bitsPerComponent: 8,
                bytesPerRow: image.width * 4, space: XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB)),
                bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
            ))
            context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        }
        let at = (y * image.width + x) * 4
        return (pixels[at], pixels[at + 2])
    }

    func testATurnedPhotoIsMeasuredAndDrawnUpright() async throws {
        let photo = try jpeg(1200, 600, orientation: 6)
        let read = await PrototypeMediaProbe.read(photo, mimeType: "image/jpeg")
        let facts = try XCTUnwrap(read)
        XCTAssertEqual([facts.width, facts.height], [600, 1200])
        let thumbnail = try file(XCTUnwrap(facts.thumbnail))
        // Orientation 6 turns the stored left side to the top.
        for image in try [
            XCTUnwrap(PrototypeMediaProbe.picture(photo, pixels: 2048)),
            XCTUnwrap(PrototypeMediaProbe.picture(thumbnail, pixels: 2048)),
        ] {
            XCTAssertEqual(Double(image.height) / Double(image.width), 2, accuracy: 0.01)
            let top = try redAndBlue(image, image.width / 2, 10)
            let bottom = try redAndBlue(image, image.width / 2, image.height - 10)
            XCTAssertGreaterThan(top.red, 200)
            XCTAssertGreaterThan(bottom.blue, 200)
        }
        let small = try XCTUnwrap(PrototypeMediaProbe.picture(thumbnail, pixels: 2048))
        XCTAssertEqual([small.width, small.height], [256, 512])
        let upright = try await PrototypeMediaProbe.read(jpeg(40, 20, orientation: 1), mimeType: "image/jpeg")
        XCTAssertEqual(upright?.width, 40)
    }

    func testAVideoHasASizeADurationAndAFirstFrame() async throws {
        let url = directory.appendingPathComponent("clip.mp4")
        let writer = try AVAssetWriter(url: url, fileType: .mp4)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: 64, AVVideoHeightKey: 32,
        ])
        let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
        writer.add(input)
        XCTAssertTrue(writer.startWriting())
        writer.startSession(atSourceTime: .zero)
        for frame in 0 ..< 5 {
            var buffer: CVPixelBuffer?
            CVPixelBufferCreate(nil, 64, 32, kCVPixelFormatType_32BGRA, nil, &buffer)
            while !input.isReadyForMoreMediaData { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertTrue(try adaptor.append(XCTUnwrap(buffer), withPresentationTime: CMTime(value: Int64(frame), timescale: 10)))
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: CMTime(value: 5, timescale: 10))
        await writer.finishWriting()
        // As the store names it: without an extension.
        let bare = try file(Data(contentsOf: url))
        let read = await PrototypeMediaProbe.read(bare, mimeType: "video/mp4")
        let facts = try XCTUnwrap(read)
        XCTAssertEqual([facts.width, facts.height], [64, 32])
        XCTAssertEqual(Double(facts.durationMs ?? 0), 500, accuracy: 120)
        XCTAssertNotNil(facts.thumbnail)
    }

    func testAFileThatIsNoImageHasNoFactsAndAnUnreadableVideoStillHas() async throws {
        let broken = try file()
        let image = await PrototypeMediaProbe.read(broken, mimeType: "image/png")
        XCTAssertNil(image)
        let video = await PrototypeMediaProbe.read(broken, mimeType: "video/webm")
        XCTAssertEqual(video, PrototypeMediaFacts())
    }

    // MARK: Answered calls

    @MainActor
    private final class Shown {
        let driver: PrototypePlatformDriver
        var session = PrototypeSession()
        var results: [PlatformCallResult] = []

        init(_ media: PrototypeDeviceMedia) throws {
            let registry = PrototypePlatformRegistry(modules: PrototypeInjectedMediaModule.all(media))
            driver = PrototypePlatformDriver(registry: registry.forPresentation(), clock: ManualClock())
            try session.show(decodeSpec("""
            {"id":"p","window":{"placement":{"type":"fullscreen"}},"data":{},
             "requires":{"platform":["mediaLibrary","camera"]},"root":{"type":"text","text":"x"}}
            """))
            driver.onComplete = { [weak self] _, result, _, _ in self?.results.append(result) }
        }

        func queue(_ call: String, _ outcome: String) throws -> String? {
            try driver.queueCallOutcome(id: "p", call: call, outcome: decodeJSON(outcome), session: session)
        }

        func call(_ call: String, _ args: String) async throws -> PlatformCallResult? {
            _ = try session.run(decodeActions(
                #"[{"type":"platform","call":"\#(call)","args":\#(args),"into":"/got"}]"#
            ))
            driver.perform(session.takePlatformCommands())
            await driver.settled()
            return results.popLast()
        }
    }

    private func outcome(_ items: PrototypeMediaItem...) -> String {
        #"{"result":{"media":[\#(items.map { "\"\($0.id)\"" }.joined(separator: ","))]}}"#
    }

    func testACallGetsItsItemsTheWayItAsked() async throws {
        let media = media()
        let (one, two, clip) = try (add(media), add(media), add(media, "video/mp4"))
        let shown = try Shown(media)
        XCTAssertNil(try shown.queue("mediaLibrary.pick", outcome(one)))
        var got = try await shown.call("mediaLibrary.pick", #"{"media":{"value":"images"}}"#)
        XCTAssertEqual(got, .success(one.json))
        XCTAssertNil(try shown.queue("mediaLibrary.pick", outcome(two)))
        got = try await shown.call("mediaLibrary.pick", #"{"media":{"value":"imagesAndVideos"},"maxItems":{"value":3}}"#)
        XCTAssertEqual(got, .success(.array([two.json])))
        XCTAssertNil(try shown.queue("camera.capture", outcome(clip)))
        got = try await shown.call("camera.capture", #"{"media":{"value":"video"}}"#)
        XCTAssertEqual(got, .success(clip.json))

        XCTAssertNil(try shown.queue("mediaLibrary.pick", outcome(one, two)))
        got = try await shown.call("mediaLibrary.pick", #"{"media":{"value":"images"}}"#)
        guard case .failure(.platformError, _)? = got else { return XCTFail("\(String(describing: got))") }
        XCTAssertNil(try shown.queue("camera.capture", outcome(clip)))
        got = try await shown.call("camera.capture", #"{"media":{"value":"image"}}"#)
        guard case .failure(.platformError, _)? = got else { return XCTFail("\(String(describing: got))") }
        XCTAssertNil(try shown.queue("mediaLibrary.pick", outcome(one)))
        media.remove([one.id])
        got = try await shown.call("mediaLibrary.pick", #"{"media":{"value":"images"}}"#)
        guard case .failure(.platformError, _)? = got else { return XCTFail("\(String(describing: got))") }
    }

    func testAQueuedResultNamesItemsThatAreHere() async throws {
        let media = media()
        let (one, two) = try (add(media), add(media))
        let shown = try Shown(media)
        for (call, result) in [
            ("mediaLibrary.pick", outcome()),
            ("mediaLibrary.pick", #"{"result":{"media":["media:made-up"]}}"#),
            ("mediaLibrary.pick", #"{"result":{"media":["hero"]}}"#),
            ("mediaLibrary.pick", #"{"result":"\#(one.id)"}"#),
            ("camera.capture", outcome(one, two)),
            ("camera.takePhoto", outcome(one)),
        ] {
            XCTAssertNotNil(try shown.queue(call, result), "\(call) \(result)")
        }
        XCTAssertNil(try shown.queue("camera.capture", #"{"error":{"code":"cancelled"}}"#))
        let cancelled = try await shown.call("camera.capture", #"{"media":{"value":"image"}}"#)
        XCTAssertEqual(cancelled, .failure(.cancelled, ""))
        let unanswered = try await shown.call("mediaLibrary.pick", #"{"media":{"value":"images"}}"#)
        guard case .failure(.unavailable, _)? = unanswered else {
            return XCTFail("\(String(describing: unanswered))")
        }
    }

    /// The viewers build their registries without the store.
    func testOnlyAnAgentWithTheStoreAdvertisesIt() {
        let with = PrototypePlatformRegistry(modules: PrototypeInjectedMediaModule.all(media()))
        let simulation = Set(PrototypePlatformRegistry.simulationCapabilities)
        XCTAssertEqual(Set(with.capabilities).subtracting(simulation), [
            "prototype_platform_mediaLibrary_v1", "prototype_platform_camera_v1",
            "prototype_platform_camera_capture_v1", "prototype_platform_media_items_v1",
            "put_prototype_media_item", "list_prototype_media", "read_prototype_media", "remove_prototype_media",
        ])
        let names = ["camera", "media_items", "mediaLibrary", "prototype_media_item"]
        XCTAssertEqual(PrototypeAgentProtocol.capabilities.filter { name in
            names.contains { name.contains("prototype_platform_\($0)") || name.contains("put_\($0)") }
        }, [])
    }

    // MARK: Bindings

    func testABindingBecomesTheItemItsPointerNames() throws {
        let image = try decodeJSON(#"{"type":"image","asset":{"data":"/photo/asset"}}"#)
        func resolve(_ root: JSONValue, _ data: String) throws -> JSONValue {
            try PrototypeDataResolver.resolveRoot(root, data: decodeJSON(data).objectFields)
        }
        XCTAssertEqual(
            try resolve(image, #"{"photo":{"asset":"media:1"}}"#),
            try decodeJSON(#"{"type":"image","asset":"media:1"}"#)
        )
        for data in ["{}", #"{"photo":"media:1"}"#, #"{"photo":{"asset":"hero"}}"#] {
            XCTAssertEqual(try resolve(image, data), image)
        }
        let tabs = try decodeJSON(
            #"{"type":"tabBar","items":[{"label":"Me","image":{"data":"/me"}},{"label":"All","image":"a"}]}"#
        )
        XCTAssertEqual(try resolve(tabs, #"{"me":"media:2/thumb"}"#).objectFields?["items"], try decodeJSON(
            #"[{"label":"Me","image":"media:2/thumb"},{"label":"All","image":"a"}]"#
        ))
    }

    func testAShownSpecDrawsTheItemItsDataHolds() throws {
        let spec = try decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"data":{"photo":"media:1"},
         "root":{"type":"column","children":[{"type":"image","asset":{"data":"/photo"}}]}}
        """)
        XCTAssertEqual(spec.root.children?.first?.asset, .single("media:1"))
    }

    func testAPatchThatAddsAViewfinderIsSeen() throws {
        func added(_ ops: String) throws -> Bool { try PrototypeCameraPreview.added(by: decodeJSON(ops)) }
        let view = #"{"type":"cameraPreview","id":"v"}"#
        XCTAssertTrue(try added(#"[{"op":"replaceNode","id":"a","node":{"type":"column","children":[\#(view)]}}]"#))
        XCTAssertFalse(try added(#"[{"op":"add","path":"/data/x","value":\#(view)}]"#))
    }
}
