@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypePlatformControlsTests: XCTestCase {
    private func spec(theme: String) throws -> PrototypeSpec {
        try decodeSpec("""
        {"id":"inputs",\(theme)"window":{"placement":{"type":"fullscreen"}},"state":{"size":"m","picked":0},
         "root":{"type":"segmentedButton","testTag":"size","stateKey":"size",
          "options":[{"value":"s","label":"Small"},{"value":"m","label":"Medium"}],
          "onTap":[{"type":"emit","name":"picked"}]}}
        """)
    }

    func testOnlyAnAuthoredPlatformDesignDrawsPlatformInputs() throws {
        XCTAssertEqual(try spec(theme: "\"theme\":{\"design\":\"platform\"},").theme?.drawsPlatformInputs, true)
        XCTAssertEqual(try spec(theme: "\"theme\":{\"design\":\"material\"},").theme?.drawsPlatformInputs, false)
        XCTAssertEqual(try spec(theme: "\"theme\":{\"mode\":\"dark\"},").theme?.drawsPlatformInputs, false)
        XCTAssertNil(try spec(theme: "").theme)
    }

    func testTheNavigationTitleIsLargeForATallVariantUnlessTheSpecSays() throws {
        func large(_ fields: String) throws -> Bool {
            try decodeSpec("""
            {"id":"bar","window":{"placement":{"type":"fullscreen"}},"root":{"type":"topAppBar","title":"Inbox"\(fields)}}
            """).root.largeNavigationTitle
        }
        XCTAssertFalse(try large(""))
        XCTAssertFalse(try large(",\"variant\":\"centerAligned\""))
        XCTAssertTrue(try large(",\"variant\":\"medium\""))
        XCTAssertTrue(try large(",\"variant\":\"large\""))
        XCTAssertFalse(try large(",\"variant\":\"large\",\"ios\":{\"navigationTitle\":\"inline\"}"))
        XCTAssertTrue(try large(",\"ios\":{\"navigationTitle\":\"large\"}"))
    }

    /// Its tag names the bar once; as a leaf it was copied onto the items and onto elements over them.
    func testABarIsAContainerWhateverItsOnTap() {
        for type in ["tabBar", "bottomNav", "topAppBar"] {
            XCTAssertEqual(prototypeAccessibilityGrouping(type: type, tappable: true), .contain)
            XCTAssertEqual(prototypeAccessibilityGrouping(type: type, tappable: false), .contain)
        }
    }

    func testSegmentsShareTheWidthAndMirrorInRightToLeft() {
        let size = CGSize(width: 300, height: 32)
        let ltr = PrototypeSegments(count: 3, size: size, rightToLeft: false)
        let rtl = PrototypeSegments(count: 3, size: size, rightToLeft: true)
        XCTAssertEqual((0 ..< 3).map { ltr.frame($0).minX }, [0, 100, 200])
        XCTAssertEqual((0 ..< 3).map { rtl.frame($0).minX }, [200, 100, 0])
        for segments in [ltr, rtl] {
            for index in 0 ..< 3 {
                XCTAssertEqual(segments.index(at: Double(segments.frame(index).midX)), index)
            }
            XCTAssertNil(segments.index(at: -1))
            XCTAssertNil(segments.index(at: 300))
            XCTAssertEqual(segments.frame(3), .zero)
        }
        XCTAssertNil(PrototypeSegments(count: 0, size: size, rightToLeft: false).index(at: 1))
        XCTAssertNil(PrototypeSegments(count: 2, size: .zero, rightToLeft: false).index(at: 0))
    }

    /// UIKit reports a changed segment itself, so only a tap on the one already chosen is ours.
    func testOnlyATapOnTheChosenSegmentIsAReselection() {
        let segments = PrototypeSegments(count: 2, size: CGSize(width: 200, height: 32), rightToLeft: false)
        XCTAssertEqual(segments.reselected(at: 150, selectedAtTouchDown: 1), 1)
        XCTAssertNil(segments.reselected(at: 50, selectedAtTouchDown: 1))
        XCTAssertNil(segments.reselected(at: 50, selectedAtTouchDown: nil))
        XCTAssertNil(segments.reselected(at: 500, selectedAtTouchDown: 1))
    }

    func testChoosingAnOptionAgainStillRunsItsActions() throws {
        let spec = try spec(theme: "\"theme\":{\"design\":\"platform\"},")
        var session = PrototypeSession()
        session.show(spec)
        XCTAssertEqual(spec.root.selectedOption(state: session.state), 1)
        let chosen = try XCTUnwrap(spec.root.tapTarget(identifier: "size.m", state: session.state))
        XCTAssertEqual(try XCTUnwrap(session.activate(chosen)).compactMap(\.name), ["picked"])
        let other = try XCTUnwrap(spec.root.tapTarget(identifier: "size.s", state: session.state))
        _ = session.activate(other)
        XCTAssertEqual(spec.root.selectedOption(state: session.state), 0)
        XCTAssertNil(spec.root.selectedOption(state: ["size": .string("xl")]))
        XCTAssertNil(spec.root.selectedOption(state: [:]))
    }

    func testAMenusDividersMakeSectionsAndEntriesKeepTheirIndex() throws {
        func sections(_ items: String) throws -> [[String]] {
            try decodeSpec("""
            {"id":"menu","window":{"placement":{"type":"fullscreen"}},"state":{"open":true},
             "root":{"type":"menu","openWhen":{"key":"open","equals":true},"items":[\(items)]}}
            """).root.menuSections.map { $0.map { "\($0.index) \($0.entry.label)" } }
        }
        let divider = "{\"type\":\"divider\"}"
        func item(_ label: String) -> String { "{\"label\":\"\(label)\"}" }
        XCTAssertEqual(try sections([item("Cut"), item("Copy")].joined(separator: ",")), [["0 Cut", "1 Copy"]])
        XCTAssertEqual(
            try sections([divider, item("Cut"), divider, divider, item("Copy"), divider].joined(separator: ",")),
            [["1 Cut"], ["4 Copy"]]
        )
    }

    func testOnlyASheetBelowItsFullHeightFloats() {
        XCTAssertEqual(prototypePlatformSheetInset(height: 400, container: 800, floats: true), 8)
        XCTAssertEqual(prototypePlatformSheetInset(height: 800, container: 800, floats: true), 0)
        XCTAssertEqual(prototypePlatformSheetInset(height: 400, container: 800, floats: false), 0)
        XCTAssertEqual(prototypePlatformSheetInset(height: nil, container: 800, floats: true), 0)
    }

    func testTheSearchRoleSetsTheLastTabApart() throws {
        func search(_ labels: [String], _ fields: String) throws -> Int? {
            let items = labels.map { "{\"label\":\"\($0)\"}" }.joined(separator: ",")
            return try decodeSpec("""
            {"id":"tabs","window":{"placement":{"type":"fullscreen"}},"root":{"type":"tabBar","items":[\(items)]\(fields)}}
            """).root.searchTab
        }
        let role = ",\"ios\":{\"tab\":{\"role\":\"search\"}}"
        XCTAssertEqual(try search(["Home", "Files", "Search"], role), 2)
        XCTAssertNil(try search(["Home", "Files", "Search"], ""))
        XCTAssertNil(try search(["Search"], role))
    }
}
