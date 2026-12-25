@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeGeneratedValuesTests: XCTestCase {
    private struct Ids: PrototypeIdGenerator {
        func next() -> String { "id-1" }
    }

    private struct Epoch: PrototypeEpochClock {
        func nowEpochMs() -> Int64 { 1_700_000_000_000 }
    }

    private struct Boundary: PrototypeUploadBoundaryGenerating {
        func nextBoundary() -> String { "b" }
    }

    private struct Inputs: PrototypeEmitContextInputs {
        func state(_: String) -> JSONValue? { nil }
        func page(_: String) -> Int? { nil }
        func data(_: String) -> JSONValue? { nil }
    }

    private func upload(_ body: String) throws -> Result<PrototypeResolvedRequest, PrototypeRequestError> {
        let action = try XCTUnwrap(decodeActions(
            #"[{"type":"request","via":"device","method":"POST","url":"https://example.com/","body":\#(body)}]"#
        ).first)
        return PrototypeRequestResolver.resolve(
            action, urlText: "https://example.com/", inputs: Inputs(),
            context: PrototypeActionContext(ids: Ids(), clock: Epoch()), boundary: Boundary()
        )
    }

    func testUploadBodiesResolveGeneratedValues() throws {
        let form = try upload(#"{"form":{"a":{"generate":"id"},"b":{"lastGenerated":true},"c":{"now":"epochMs"}}}"#).get()
        XCTAssertEqual(
            form.uploadBody.map { String(decoding: $0.data, as: UTF8.self) }, "a=id-1&b=id-1&c=1700000000000"
        )
        let multipart = try upload(#"{"multipart":[{"name":"ref","value":{"generate":"id"}}]}"#).get()
        XCTAssertEqual(
            multipart.uploadBody.map { String(decoding: $0.data, as: UTF8.self) },
            "--b\r\nContent-Disposition: form-data; name=\"ref\"\r\n\r\nid-1\r\n--b--\r\n"
        )
    }

    func testAnUploadFieldWithNoGeneratedValueYetFailsAsUnset() throws {
        guard case let .failure(error) = try upload(#"{"form":{"a":{"lastGenerated":true}}}"#) else {
            return XCTFail("lastGenerated resolved with nothing generated")
        }
        XCTAssertEqual(error.code, .lastGeneratedUnset)
    }

    /// The shared corpus case: the validators of all three runtimes refuse it at the same path.
    func testAPlatformCallbackDoesNotInheritLastGenerated() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("test/fixtures/prototype-spec/invalid/platform-callback-last-generated.json")
        let fixture = try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: url)).objectFields ?? [:]
        let spec = try JSONEncoder().encode(XCTUnwrap(fixture["spec"]))
        XCTAssertThrowsError(try PrototypeSpecStrictValidator.validate(data: spec)) { error in
            guard case let PrototypeLoadError.invalidSpec(path, message) = error else {
                return XCTFail("\(error)")
            }
            XCTAssertEqual(path, fixture["expectedPath"]?.stringValue)
            XCTAssertTrue(message.contains("lastGenerated_unset"), message)
        }
        // A request's follow-ups run in the context of the list that sent it.
        XCTAssertNoThrow(try PrototypeSpecStrictValidator.validate(data: Data("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"data":{"note":""},
         "root":{"type":"button","label":"Go","onTap":[
           {"type":"setData","path":"/data/note","value":{"generate":"id"}},
           {"type":"request","url":"https://example.com/","onSuccess":[
             {"type":"setData","path":"/data/note","value":{"lastGenerated":true}}]}]}}
        """.utf8)))
    }
}
