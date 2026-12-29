@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeM3ExpressiveTests: XCTestCase {
    private func shown(_ children: String) throws -> (PrototypeSession, [PrototypeNode]) {
        let spec = try decodeSpec("""
        {"id":"m3","window":{"placement":{"type":"fullscreen"}},"state":{"n":0},
         "root":{"type":"column","children":[\(children)]}}
        """)
        var session = PrototypeSession()
        session.show(spec)
        return (session, spec.root.children ?? [])
    }

    func testTheAgentAdvertisesTheComponents() {
        XCTAssertTrue(PrototypeAgentProtocol.capabilities.contains(PrototypeM3Expressive.capability))
    }

    func testASplitButtonsEntriesRunTheirActions() throws {
        var (session, nodes) = try shown("""
        {"type":"button","testTag":"save","label":"Save","onTap":[{"type":"emit","name":"save"}],
         "split":{"menu":[{"label":"Save as","onTap":[{"type":"emit","name":"save_as"}]},{"type":"divider"},
          {"label":"Discard","enabled":false}]}}
        """)
        let entries = nodes[0].menuSections.flatMap { $0 }
        XCTAssertEqual(entries.map(\.index), [0, 2])
        XCTAssertEqual(session.activate(.menuItem(nodes[0], entries[0].entry))?.map(\.name), ["save_as"])
        XCTAssertNil(session.activate(.menuItem(nodes[0], entries[1].entry)))
        XCTAssertEqual(session.activate(.node(nodes[0]))?.map(\.name), ["save"])
    }

    func testAFloatingButtonsItemsRunTheirActions() throws {
        var (session, nodes) = try shown("""
        {"type":"fab","testTag":"new","icon":"add","menu":{"items":[
         {"icon":"edit","label":"Note","onTap":[{"type":"emit","name":"note"}]},
         {"icon":"photo_camera","label":"Photo","onTap":[{"type":"emit","name":"photo"}]}]}}
        """)
        let items = try XCTUnwrap(nodes[0].fabItems)
        XCTAssertEqual(items.map(\.label), ["Note", "Photo"])
        XCTAssertEqual(session.activate(.appBarButton(items[1]))?.map(\.name), ["photo"])
    }

    func testMenuTextIsMappedLikeAnyLabel() throws {
        func mapped(_ json: String) throws -> [String: JSONValue] {
            var fields = try JSONDecoder().decode([String: JSONValue].self, from: Data(json.utf8))
            PrototypeRepeat.bindTextFields(&fields) { $0.uppercased() }
            return fields
        }
        let button = try mapped(#"{"type":"button","split":{"menu":[{"label":"a","trailingText":"b"}]}}"#)
        guard case let .array(entries)? = button["split"]?.objectFields?["menu"] else { return XCTFail("no menu") }
        XCTAssertEqual(entries.first?.objectFields?["label"], .string("A"))
        XCTAssertEqual(entries.first?.objectFields?["trailingText"], .string("B"))
        let text = try mapped(#"{"type":"text","menu":{"items":[{"label":"a"}]}}"#)
        guard case let .array(kept)? = text["menu"]?.objectFields?["items"] else { return XCTFail("no items") }
        XCTAssertEqual(kept.first?.objectFields?["label"], .string("a"))
    }

    func testAButtonWithAMenuKeepsTheTagsInsideIt() {
        XCTAssertEqual(prototypeAccessibilityGrouping(type: "button", tappable: true), .leaf)
        XCTAssertEqual(prototypeAccessibilityGrouping(type: "button", tappable: true, opensMenu: true), .contain)
    }

    func testTheWaveFollowsTheValueOrSlidesThrough() {
        XCTAssertEqual(PrototypeM3Expressive.waveSpan(fraction: 1.5, phase: nil).end, 1)
        XCTAssertEqual(PrototypeM3Expressive.waveSpan(fraction: nil, phase: nil).end, 0.3)
        let last = PrototypeM3Expressive.waveSpan(fraction: nil, phase: 1)
        XCTAssertEqual(last.start, 1, accuracy: 0.001)
        XCTAssertEqual(last.end, 1)
    }

    func testTheLobesStayInsideTheRadius() {
        let points = PrototypeM3Expressive.lobes(7, radius: 10, depth: 0.14, center: .zero)
        let reach = points.map { hypot($0.x, $0.y) }
        XCTAssertLessThanOrEqual(reach.max() ?? 0, 10.001)
        XCTAssertGreaterThanOrEqual(reach.min() ?? 0, 7.199)
    }
}
