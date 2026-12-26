@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Answers with `outcome`, or waits for `cancel` or `finish` when there is none.
@MainActor
private final class FakeShareSheet: PrototypeShareSheet {
    var outcome: PrototypeShareOutcome?
    private(set) var opened: [PrototypeShareContent] = []
    private(set) var cancels = 0
    private var waiting: CheckedContinuation<PrototypeShareOutcome, Never>?

    init(_ outcome: PrototypeShareOutcome? = nil) { self.outcome = outcome }

    func open(_ content: PrototypeShareContent) async -> PrototypeShareOutcome {
        guard !Task.isCancelled else { return .cancelled }
        opened.append(content)
        if let outcome { return outcome }
        return await withCheckedContinuation { waiting = $0 }
    }

    func cancel() {
        cancels += 1
        finish(.cancelled)
    }

    func finish(_ outcome: PrototypeShareOutcome) {
        waiting?.resume(returning: outcome)
        waiting = nil
    }
}

@MainActor
final class PrototypeShareRuntimeTests: XCTestCase {
    private let mail = PrototypeShareOutcome.shared(target: "com.apple.UIKit.activity.Mail")

    private func module(_ sheet: FakeShareSheet, slot: PrototypeShareSlot = .init()) -> PrototypeShareModule {
        let module = PrototypeShareModule(sheet: sheet, slot: slot)
        let assets = PrototypeUploadAssets(bytes: ["photo": Data([1, 2]), "receipt": Data([3, 4, 5])])
        module.assets = { assets }
        return module
    }

    private func call(_ args: String) throws -> PlatformCall {
        try PlatformCall(callId: "c", call: "share.open", args: XCTUnwrap(decodeJSON(args).objectFields))
    }

    private func code(_ result: PlatformCallResult) -> PlatformErrorCode? {
        if case let .failure(code, _) = result { code } else { nil }
    }

    /// Lets every task that can run do so.
    private func settle() async {
        for _ in 0 ..< 20 {
            await Task.yield()
        }
    }

    func testACompletedActivityReportsItsTypeAndASummary() async throws {
        let sheet = FakeShareSheet(mail)
        let result = try await module(sheet).call(call(#"{"text":"Hi","url":"https://example.com/a","subject":"Look"}"#))
        XCTAssertEqual(sheet.opened, [.init(text: "Hi", url: "https://example.com/a", subject: "Look")])
        guard case let .success(value) = result else { return XCTFail("Expected a result") }
        XCTAssertEqual(value, try decodeJSON("""
        {"outcome":"shared","target":"com.apple.UIKit.activity.Mail","items":{"text":"Hi",
         "url":"https://example.com/a","subject":"Look","images":0,"files":[],"contact":false}}
        """))
    }

    func testImagesFilesAndAContactReachTheSheet() async throws {
        let sheet = FakeShareSheet(mail)
        let result = try await module(sheet).call(call("""
        {"images":["photo"],"contact":{"name":"Ada"},
         "files":[{"asset":"receipt","name":"r.pdf","mimeType":"application/pdf"}]}
        """))
        let content = try XCTUnwrap(sheet.opened.first)
        XCTAssertEqual(content.images, [Data([1, 2])])
        XCTAssertEqual(content.files.map(\.name), ["r.pdf", "contact.vcf"])
        XCTAssertEqual(content.files.map(\.mimeType), ["application/pdf", "text/x-vcard"])
        XCTAssertEqual(content.files.first?.data, Data([3, 4, 5]))
        XCTAssertTrue(String(decoding: content.files[1].data, as: UTF8.self).contains("FN:Ada"))
        guard case let .success(value) = result else { return XCTFail("Expected a result") }
        XCTAssertEqual(value.objectFields?["items"], try decodeJSON("""
        {"images":1,"contact":true,"files":[{"name":"r.pdf","mimeType":"application/pdf","bytes":3}]}
        """))
    }

    func testEveryOtherEndingIsATypedFailure() async throws {
        let cases: [(PrototypeShareOutcome, PlatformErrorCode)] = [
            (.cancelled, .cancelled), (.unavailable, .unavailable), (.failed, .platformError),
        ]
        for (outcome, expected) in cases {
            let result = try await module(FakeShareSheet(outcome)).call(call(#"{"text":"s3cret"}"#))
            guard case let .failure(code, message) = result else { return XCTFail("Expected a failure") }
            XCTAssertEqual(code, expected)
            XCTAssertFalse(message.contains("s3cret"), "the call is sensitive")
        }
    }

    func testBadArgumentsOpenNoSheetAndNameNoValue() async throws {
        let sheet = FakeShareSheet(mail)
        for args in [#"{"subject":"s3cret"}"#, #"{"images":["s3cret"]}"#, #"{"url":"ftp://s3cret"}"#] {
            let result = try await module(sheet).call(call(args))
            guard case let .failure(code, message) = result else { return XCTFail("Expected a failure") }
            XCTAssertEqual(code, .invalidArgs)
            XCTAssertFalse(message.contains("s3cret"), message)
        }
        XCTAssertTrue(sheet.opened.isEmpty)
    }

    func testASecondShareIsBusyInEveryPresentation() async throws {
        let sheet = FakeShareSheet()
        let first = module(sheet)
        let second = first.forPresentation()
        let share = try call(#"{"text":"Hi"}"#)
        let running = Task { await first.call(share) }
        await settle()
        XCTAssertEqual(sheet.opened.count, 1)
        let busy = await second.call(share)
        XCTAssertEqual(code(busy), .tooManyInFlight)
        second.stop()
        XCTAssertEqual(sheet.cancels, 0, "a presentation only closes its own sheet")
        sheet.finish(mail)
        let done = await running.value
        XCTAssertNil(code(done))
        sheet.outcome = mail
        let next = await second.call(share)
        XCTAssertNil(code(next))
    }

    func testCancellingTheCallClosesTheSheet() async throws {
        let sheet = FakeShareSheet()
        let module = module(sheet)
        let share = try call(#"{"text":"Hi"}"#)
        let running = Task { await module.call(share) }
        await settle()
        running.cancel()
        let result = await running.value
        XCTAssertEqual(code(result), .cancelled)
        XCTAssertEqual(sheet.cancels, 1)
        sheet.outcome = mail
        let next = await module.call(share)
        XCTAssertNil(code(next))
    }

    func testASheetThatClosesIsACancelOnlyWhenNothingWasPicked() {
        var progress = PrototypeShareProgress()
        XCTAssertFalse(progress.isAbandoned)
        progress.close()
        XCTAssertTrue(progress.isAbandoned)

        // An iPad's popover closes first, then the activity runs.
        progress = PrototypeShareProgress()
        progress.pick()
        progress.close()
        XCTAssertFalse(progress.isAbandoned)
        XCTAssertEqual(progress.end(activity: "mail", completed: true, failed: false), .shared(target: "mail"))
        XCTAssertEqual(progress.end(activity: "mail", completed: false, failed: true), .failed)
        XCTAssertEqual(progress.end(activity: "mail", completed: false, failed: false), .cancelled)
    }

    func testBackingOutOfAnActivityLeavesTheSheetUp() {
        var progress = PrototypeShareProgress()
        progress.pick()
        XCTAssertNil(progress.end(activity: "mail", completed: false, failed: false))
        progress.close()
        XCTAssertTrue(progress.isAbandoned)
        XCTAssertEqual(progress.end(activity: nil, completed: false, failed: false), .cancelled)
    }

    func testEachFileKeepsItsNameAndTheCopiesGo() throws {
        let file = PrototypeShareFile(name: "r.pdf", mimeType: "application/pdf", data: Data([1]))
        let files = try PrototypeShareFiles.write([file, file])
        XCTAssertEqual(files.urls.map(\.lastPathComponent), ["r.pdf", "r.pdf"])
        XCTAssertEqual(Set(files.urls).count, 2)
        XCTAssertEqual(try Data(contentsOf: files.urls[1]), Data([1]))
        files.remove()
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.directory.path))
    }

    // MARK: through a session

    private func shown(_ action: String) throws -> (PrototypeSession, [PrototypePlatformJob]) {
        var session = PrototypeSession()
        try session.show(decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["share","secureStorage"]},
         "state":{"user":"Ada","token":"hunter2","seen":"no"},"data":{"title":"Post","photo":"photo"},
         "storage":{"version":1,"keys":["state:user"],"secure":["state:token"]},"root":{"type":"text","text":"x"}}
        """))
        _ = try session.run(decodeActions("[\(action)]"))
        let jobs = session.takePlatformCommands().compactMap { command in
            if case let .start(job) = command { job } else { nil }
        }
        return (session, jobs)
    }

    func testPlaceholdersReadStateAndDataButNeverASecureValue() throws {
        let (_, jobs) = try shown("""
        {"type":"platform","call":"share.open","args":{"text":{"value":"{user}: {data:/title} {token}"},
         "images":{"value":[{"data":"/photo"}]}}}
        """)
        XCTAssertEqual(jobs.first?.call.args, [
            "text": .string("Ada: Post {token}"), "images": .array([.string("photo")]),
        ])
    }

    func testABindingToASecureKeyOpensNoSheet() throws {
        let (session, jobs) = try shown("""
        {"type":"platform","call":"share.open","args":{"text":{"state":"token"}},
         "onError":[{"type":"setState","key":"seen","value":"error"}]}
        """)
        XCTAssertTrue(jobs.isEmpty)
        XCTAssertEqual(session.state["seen"], .string("error"))
    }

    func testTheSheetWaitsForTheUserUnlessTheActionSetsATimeout() throws {
        let share = #""type":"platform","call":"share.open","args":{"text":{"value":"Hi"}}"#
        XCTAssertEqual(try shown("{\(share)}").1.first?.waitsForUser, true)
        let timed = try shown("{\(share),\"timeoutMs\":2000}").1.first
        XCTAssertEqual(timed?.waitsForUser, false)
        XCTAssertEqual(timed?.timeoutMs, 2000)
    }

    func testAClosedSheetRunsOnError() throws {
        var (session, jobs) = try shown("""
        {"type":"platform","call":"share.open","args":{"text":{"value":"Hi"}},
         "onError":[{"type":"setState","key":"seen","value":"error"}]}
        """)
        let id = try XCTUnwrap(jobs.first?.call.callId)
        let events = session.completePlatformCall(id, .failure(.cancelled, "closed"), durationMs: 1)
        XCTAssertEqual(session.state["seen"], .string("error"))
        XCTAssertEqual(
            events.first { $0.name == "prototype_platform" }?.payload.objectFields?["error"]?.objectFields?["code"],
            .string("cancelled")
        )
    }

    func testARowFillsInItsOwnPlaceholders() throws {
        let spec = try decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["share"]},"root":{"type":"column",
         "repeat":{"as":"row","items":[{"name":"Pen"},{"name":"Ink"}]},"children":[{"type":"button","label":"Share",
         "onTap":[{"type":"platform","call":"share.open","args":{"text":{"value":"{index} {row.name} for {user}"},
         "subject":{"item":"name"}}}]}]}}
        """)
        let args = nodes("button", in: spec.root).compactMap { $0.onTap?.first?.args }
        let texts: [JSONValue?] = args.map { $0["text"] }
        XCTAssertEqual(texts, [
            JSONValue.object(["value": .string("0 Pen for {user}")]),
            JSONValue.object(["value": .string("1 Ink for {user}")]),
        ])
        XCTAssertEqual(args.last?["subject"], JSONValue.object(["value": .string("Ink")]))
    }
}
