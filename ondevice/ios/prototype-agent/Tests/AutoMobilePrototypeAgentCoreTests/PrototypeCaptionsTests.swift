@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeCaptionsTests: XCTestCase {
    private typealias Cue = PrototypeCaptions.Cue

    /// The files the Kotlin reader gets too.
    func testTheSharedFilesGiveTheSameCuesOnEveryPlatform() throws {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0 ..< 5 {
            root.deleteLastPathComponent()
        }
        let file = root.appendingPathComponent("test/fixtures/prototype-captions/webvtt.json")
        let cases = try JSONDecoder().decode([[String: JSONValue]].self, from: Data(contentsOf: file))
        XCTAssertGreaterThan(cases.count, 8)
        for test in cases {
            let name = test["name"]?.stringValue ?? ""
            let cues = try PrototypeCaptions.webVtt(XCTUnwrap(test["vtt"]?.stringValue))
            // Every expected cue can be read, so the `/data` reader gives them as they are.
            XCTAssertEqual(cues, PrototypeCaptions.cues(test["cues"]), name)
            guard case let .array(moments)? = test["at"] else { return XCTFail("no moments") }
            for moment in moments.compactMap(\.objectFields) {
                let position = try Int(XCTUnwrap(moment["positionMs"]?.numberValue))
                XCTAssertEqual(
                    PrototypeCaptions.shown(cues ?? [], at: position), moment["text"]?.stringValue,
                    "\(name) at \(position)"
                )
            }
        }
    }

    func testADataArrayGivesItsCuesWithoutTheOnesThatCantBeRead() throws {
        let data = try JSONDecoder().decode(JSONValue.self, from: Data("""
        [{"startMs":0,"endMs":1500,"text":"Hello"},{"startMs":5,"endMs":5,"text":"Never"},
         {"startMs":1500,"endMs":3000},"Welcome",{"startMs":1500,"endMs":3000,"text":"<b>"}]
        """.utf8))
        XCTAssertEqual(PrototypeCaptions.cues(data), [
            Cue(startMs: 0, endMs: 1500, text: "Hello"), Cue(startMs: 1500, endMs: 3000, text: "<b>"),
        ])
        XCTAssertNil(PrototypeCaptions.cues(.object([:])))
        XCTAssertNil(PrototypeCaptions.cues(nil))
    }
}
