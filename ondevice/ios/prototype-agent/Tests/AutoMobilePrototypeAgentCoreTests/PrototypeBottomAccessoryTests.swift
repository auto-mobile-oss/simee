@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeBottomAccessoryTests: XCTestCase {
    private func spec(_ host: String, _ accessory: String, target: String = "main") -> String {
        let own = host == "text"
            ? "\"text\":\"tab\"" : "\"stateKey\":\"tab\",\"items\":[{\"label\":\"A\",\"icon\":\"home\"},{\"label\":\"B\",\"icon\":\"person\"}]"
        return """
        {"id":"a","window":{"placement":{"type":"fullscreen"}},"state":{"tab":0,"on":false},"root":{"type":"column","children":[
        {"type":"button","label":"Top","onTap":[{"type":"scrollTo","scroll":"\(target)","to":"end"}]},
        {"type":"scroll","id":"main","child":{"type":"text","text":"x"}},
        {"type":"\(host)",\(own),"ios":{"bottomAccessory":\(accessory)}}]}}
        """
    }

    private func refusal(_ spec: String) -> String? {
        do {
            try PrototypeSpecStrictValidator.validate(data: Data(spec.utf8))
            return nil
        } catch let PrototypeLoadError.invalidSpec(path, _) { return path } catch { return "\(error)" }
    }

    func testABarsAccessoryIsPartOfTheTree() throws {
        let rows = """
        {"type":"scroll","id":"queue","child":{"type":"row","repeat":{"items":[{"n":"a"},{"n":"b"}],"as":"item"},"children":[{"type":"text","text":"{item.n}"}]}}
        """
        for host in ["tabBar", "bottomNav"] {
            XCTAssertNil(refusal(spec(host, rows, target: "queue")), host)
            let bar = try XCTUnwrap(try decodeSpec(spec(host, rows)).root.children?.last)
            XCTAssertNil(bar.ios?.bottomAccessory)
            XCTAssertEqual(bar.child?.id, "queue")
            XCTAssertEqual(bar.child?.child?.children?.map(\.text), ["a", "b"])
        }
    }

    func testARefusalNamesTheAuthoredPath() {
        let absent = "{\"type\":\"row\",\"children\":[{\"type\":\"switch\",\"label\":\"On\",\"stateKey\":\"absent\"}]}"
        XCTAssertEqual(
            refusal(spec("tabBar", absent)), "root.children[2].ios.bottomAccessory.children[0].stateKey"
        )
        // Nothing draws it there, so nothing in it is looked at.
        XCTAssertNil(refusal(spec("text", absent)))
        XCTAssertEqual(
            refusal(spec("text", "{\"type\":\"scroll\",\"id\":\"queue\",\"child\":{\"type\":\"text\",\"text\":\"x\"}}", target: "queue")),
            "root.children[0].onTap[0].scroll"
        )
    }
}
