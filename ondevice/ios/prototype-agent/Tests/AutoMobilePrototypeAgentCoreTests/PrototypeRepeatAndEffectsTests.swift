@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeRepeatAndEffectsTests: XCTestCase {
    func testARepeatedWebViewBindsItsNavigationHandlers() throws {
        let spec = try decodeSpec("""
        {"id":"web","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["webview"]},
         "root":{"type":"column","repeat":{"as":"row","items":[{"id":"a","name":"Ann"},{"id":"b","name":"Bob"}]},
          "children":[{"type":"webView","url":"https://example.com/","allowedOrigins":["https://example.com"],
           "onNavigate":[{"type":"emit","name":"nav_{row.id}","context":{"who":{"item":"name"}}}],
           "onBlockedNavigation":[{"type":"emit","name":"blocked_{row.id}","context":{"at":{"index":true}}}]}]}}
        """)
        func actions(_ values: [JSONValue]) throws -> [PrototypeAction] {
            try JSONDecoder().decode([PrototypeAction].self, from: JSONEncoder().encode(values))
        }
        let views = nodes("webView", in: spec.root)
        XCTAssertEqual(views.count, 2)
        var session = PrototypeSession()
        session.show(spec)
        for (index, (view, row)) in zip(views, [("a", "Ann"), ("b", "Bob")]).enumerated() {
            let navigated = try XCTUnwrap(session.run(actions(view.webViewOnNavigate)).first)
            XCTAssertEqual(navigated.name, "nav_\(row.0)")
            XCTAssertEqual(navigated.context, ["who": .string(row.1)])
            let blocked = try XCTUnwrap(session.run(actions(view.webViewOnBlockedNavigation)).first)
            XCTAssertEqual(blocked.name, "blocked_\(row.0)")
            XCTAssertEqual(blocked.context, ["at": .number(Double(index))])
        }
    }

    func testARepeatedChipBadgeAndImageBindTheirRow() throws {
        let spec = try decodeSpec("""
        {"id":"rows","window":{"placement":{"type":"fullscreen"}},
         "root":{"type":"column","repeat":{"as":"row","items":[{"id":"a","likes":3},{"id":"b","likes":4}]},
          "children":[{"type":"image","asset":"photo_{row.id}"},{"type":"chip","label":"Like {row.likes}"},
           {"type":"badge","text":"#{index}"}]}}
        """)
        XCTAssertEqual(nodes("image", in: spec.root).map { $0.asset }, ["photo_a", "photo_b"])
        XCTAssertEqual(nodes("chip", in: spec.root).map { $0.label }, ["Like 3", "Like 4"])
        XCTAssertEqual(nodes("badge", in: spec.root).map { $0.text }, ["#0", "#1"])
    }

    func testEffectsThatSamplePixelsAreOmittedOverPlatformViews() throws {
        func node(_ json: String) throws -> PrototypeNode {
            try JSONDecoder().decode(PrototypeNode.self, from: Data(json.utf8))
        }
        let web = #"{"type":"webView","url":"https://example.com/","allowedOrigins":["https://example.com"]}"#
        let map = #"{"type":"map","camera":{"lat":0,"lng":0,"zoom":1}}"#
        for view in [web, map] {
            XCTAssertTrue(try PrototypeEffects.hasPlatformBackedSubtree(node(view)), view)
            XCTAssertTrue(
                try PrototypeEffects.hasPlatformBackedSubtree(node(#"{"type":"column","children":[\#(view)]}"#)), view
            )
        }
        XCTAssertFalse(try PrototypeEffects.hasPlatformBackedSubtree(node(#"{"type":"text","text":"x"}"#)))
    }
}
