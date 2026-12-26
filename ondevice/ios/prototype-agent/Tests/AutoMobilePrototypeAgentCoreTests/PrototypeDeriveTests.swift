@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeDeriveTests: XCTestCase {
    private func fixture(_ path: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0 ..< 5 {
            root.deleteLastPathComponent()
        }
        return try Data(contentsOf: root.appendingPathComponent("test/fixtures/prototype-spec/\(path)"))
    }

    /// The evaluation cases the Rust and Kotlin evaluators read too.
    func testTheSharedCollectionCasesGiveTheSharedValues() throws {
        let cases = try JSONDecoder().decode([[String: JSONValue]].self, from: fixture("derive/collections.json"))
        var checked = 0
        for test in cases {
            guard let expected = test["expected"]?.objectFields else { continue }
            let entries = try PrototypeDerivedCollections.entries(test["spec"]?.objectFields?["derive"])
            let values = PrototypeDerive.evaluate(
                entries, data: test["data"]?.objectFields, state: test["state"]?.objectFields ?? [:]
            )
            XCTAssertEqual(values, expected, "\(test["name"] ?? .null)")
            checked += 1
        }
        XCTAssertGreaterThan(checked, 10)
    }

    /// `equalsKey` compares structure: numbers by value inside arrays and objects too.
    func testEqualsKeyComparesStructure() throws {
        let shared = try JSONDecoder().decode([String: JSONValue].self, from: fixture("derive/equals-key-structural.json"))
        let condition = PrototypeCondition.equalsKey(key: "chosen", other: "saved")
        guard case let .array(changes)? = shared["changes"] else { return XCTFail("no changes") }
        for change in changes.compactMap(\.objectFields) {
            let state = try XCTUnwrap(change["state"]?.objectFields)
            XCTAssertEqual(.bool(condition.holds(state)), change["enabled"], "\(change["about"] ?? .null)")
        }
        XCTAssertGreaterThan(changes.count, 8)
    }

    /// One data source for a list, its detail screen and the lists inside the chosen row.
    func testADetailScreenReadsTheSelectedRow() throws {
        let data = try fixture("valid/derive-first-detail.json")
        XCTAssertNoThrow(try PrototypeSpecStrictValidator.validate(data: data))
        let spec = try JSONDecoder().decode(PrototypeSpec.self, from: data)
        func lines(_ selected: String) throws -> [String] {
            let shown = try spec.replacingDerivedInputs(
                data: spec.data, state: ["selected": .string(selected)],
                changed: PrototypeDeriveChanges(stateKeys: ["selected"])
            )
            let detail = try XCTUnwrap(shown.root.screens?["detail"])
            return nodes("text", in: detail).compactMap(\.text).filter { !$0.contains("derived:") }
        }
        XCTAssertEqual(
            try lines("a"),
            ["Nothing in this order", "2 x Green tea", "- Loose leaf", "- Gift wrap", "1 x Mug"]
        )
        XCTAssertEqual(try lines("b"), ["Nothing in this order", "3 x Notebook", "- Dotted"])
        XCTAssertEqual(try lines("c"), ["Nothing in this order"])
    }
}
