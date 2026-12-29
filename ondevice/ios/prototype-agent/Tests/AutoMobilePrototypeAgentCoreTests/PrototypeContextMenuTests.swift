@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeContextMenuTests: XCTestCase {
    private func shown() throws -> (PrototypeSession, PrototypeNode) {
        let spec = try decodeSpec("""
        {"id":"menus","window":{"placement":{"type":"fullscreen"}},"state":{"open":true},
         "root":{"type":"column","children":[
          {"type":"contextMenu","testTag":"photo","child":{"type":"text","testTag":"body","text":"Lake"},"items":[
           {"label":"Share","onTap":[{"type":"emit","name":"share"}]},{"type":"divider"},
           {"label":"Delete","enabled":false}]},
          {"type":"popover","testTag":"details","openWhen":{"key":"open","equals":true},
           "child":{"type":"text","testTag":"when","text":"Taken in May"}}]}}
        """)
        var session = PrototypeSession()
        session.show(spec)
        return (session, spec.root)
    }

    func testAnEntryRunsItsActionsAndADisabledOneIsNotATarget() throws {
        var (session, root) = try shown()
        let entry = try XCTUnwrap(root.tapTarget(identifier: "photo.0", state: session.state))
        XCTAssertEqual(try XCTUnwrap(session.activate(entry)).map(\.name), ["share"])
        XCTAssertNil(root.tapTarget(identifier: "photo.1", state: session.state))
        XCTAssertNil(root.tapTarget(identifier: "photo.2", state: session.state))
        XCTAssertNotNil(root.tapTarget(identifier: "body", state: session.state))
    }

    func testAPopoverBlocksThePageUntilItsKeyCloses() throws {
        var (session, root) = try shown()
        XCTAssertEqual(root.openModals(state: session.state, pages: [:]).map(\.type), ["popover"])
        XCTAssertTrue(root.blocksPage(state: session.state, pages: [:]))
        let popover = try XCTUnwrap(nodes("popover", in: root).first)
        _ = session.closeModal(popover)
        XCTAssertEqual(session.state["open"], .bool(false))
        XCTAssertFalse(root.blocksPage(state: session.state, pages: [:]))
        XCTAssertNil(root.tapTarget(identifier: "when", state: session.state))
    }

    func testTheAgentAdvertisesTheNodes() {
        XCTAssertTrue(PrototypeCapabilityLists.agent.contains("prototype_context_menu_v1"))
    }
}
