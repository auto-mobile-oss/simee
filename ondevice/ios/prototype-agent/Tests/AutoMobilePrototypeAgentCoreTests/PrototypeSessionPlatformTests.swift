@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeSessionPlatformTests: XCTestCase {
    private func shown(_ fields: String) throws -> PrototypeSession {
        var session = PrototypeSession()
        try session.show(decodeSpec("""
        {"id":"p","window":{"placement":{"type":"fullscreen"}},"state":{"seen":false},"data":{"name":"Ann"},
         \(fields),"root":{"type":"text","text":"x"}}
        """))
        return session
    }

    private func startedCalls(_ session: inout PrototypeSession) -> [String] {
        session.takePlatformCommands().compactMap { command in
            if case let .start(job) = command { return job.call.callId }
            return nil
        }
    }

    func testACompletionEventCountsTheCallsItsFollowUpsStart() throws {
        var session = try shown(#""requires":{"platform":["clipboard"]}"#)
        let copy = #""type":"platform","call":"clipboard.copy","args":{"text":{"value":"x"}}"#
        _ = try session.run(decodeActions("[{\(copy),\"onSuccess\":[{\"type\":\"emit\",\"name\":\"copied\"},{\(copy)}]}]"))
        let first = try XCTUnwrap(startedCalls(&session).first)
        let events = session.completePlatformCall(first, .success(.object([:])), durationMs: 1)
        XCTAssertEqual(events.map(\.name), ["prototype_platform", "copied"], "the completion still comes first")
        XCTAssertEqual(events.map(\.sequence), events.map(\.sequence).sorted())
        XCTAssertEqual(events.first?.payload.objectFields?["inFlight"], .number(1))
        let second = try XCTUnwrap(startedCalls(&session).first)
        let last = session.completePlatformCall(second, .success(.object([:])), durationMs: 1)
        XCTAssertEqual(last.first?.payload.objectFields?["inFlight"], .number(0))
    }

    private func reported(_ events: [PrototypeEvent]) -> [String] {
        events.filter { $0.name == "prototype_platform" }.map {
            let fields = $0.payload.objectFields ?? [:]
            return (fields["error"]?.objectFields?["code"] ?? fields["outcome"])?.stringValue ?? "?"
        }
    }

    private func paste(into: String?, _ more: String = "") throws -> [PrototypeAction] {
        let target = into.map { #","into":"\#($0)""# } ?? ""
        return try decodeActions(#"[{"type":"platform","call":"clipboard.paste","args":{}\#(target)\#(more)}]"#)
    }

    func testANewerCallIntoAnOverlappingPlaceEndsTheOlderOne() throws {
        for (older, newer) in [("/data/a", "/data/a"), ("/data/a/b", "/data/a"), ("/data/a", "/data/a/b")] {
            var session = try shown(#""requires":{"platform":["clipboard"]}"#)
            let more = #","onError":[{"type":"setState","key":"seen","value":true}]"#
            XCTAssertEqual(try reported(session.run(paste(into: older, more))), [])
            let first = try XCTUnwrap(startedCalls(&session).first)
            XCTAssertEqual(try reported(session.run(paste(into: newer))), ["cancelled"], "\(older) then \(newer)")
            XCTAssertEqual(session.state["seen"], .bool(false), "no follow-up")
            XCTAssertNil(session.spec?.data?["a__meta"], "no write")
            let commands = session.takePlatformCommands()
            guard commands.count == 2, case let .cancel(id) = commands[0], case let .start(job) = commands[1]
            else { return XCTFail("\(commands)") }
            XCTAssertEqual(id, first)
            XCTAssertEqual(job.supersedes, [first])
        }
    }

    func testCallsIntoSeparatePlacesDoNotEndEachOther() throws {
        var session = try shown(#""requires":{"platform":["clipboard"]}"#)
        for into in ["/data/a", "/data/ab", nil, nil] {
            XCTAssertEqual(try reported(session.run(paste(into: into))), [])
        }
        XCTAssertEqual(startedCalls(&session).count, 4)
    }

    func testANewerCallThatCannotStartStillEndsTheOlderOne() throws {
        var session = try shown(#""requires":{"platform":["clipboard"]}"#)
        _ = try session.run(paste(into: "/data/a"))
        let bad = #"[{"type":"platform","call":"clipboard.copy","args":{"text":{"data":"/missing"}},"into":"/data/a"}]"#
        XCTAssertEqual(try reported(session.run(decodeActions(bad))), ["cancelled", "invalid_args"])
    }

    private static let channel = #"""
    "requires":{"platform":["realtime"]},"channels":{"chat":{"kind":"websocket","url":"wss://example.com/",
      "headers":{"X-Name":{"data":"/name"},"X-Missing":{"data":"/missing"},"X-Text":"{seen}"}}}
    """#

    func testAChannelEffectThatThrowsChangesNothing() throws {
        var session = try shown(Self.channel)
        let before = session
        var effect = PrototypeChannelEffect(
            channel: "chat", declaration: [:], state: .object(["status": .string("open")])
        )
        effect.eventName = "realtime.message"
        effect.actions = [.object(["type": .number(1)])]
        XCTAssertThrowsError(try session.applyChannelEffect(effect))
        XCTAssertEqual(session.spec?.platformState, before.spec?.platformState)
        XCTAssertEqual(session.lastSequence, before.lastSequence)
        // The same effect with readable actions applies whole.
        effect.actions = [.object(["type": .string("setState"), "key": .string("seen"), "value": .bool(true)])]
        XCTAssertFalse(try session.applyChannelEffect(effect).isEmpty)
        XCTAssertEqual(session.state["seen"], .bool(true))
        XCTAssertEqual(
            session.spec?.platformState["realtime"], .object(["chat": .object(["status": .string("open")])])
        )
    }

    func testEveryResolvedChannelHeaderIsText() throws {
        let headers = try shown(Self.channel).resolvedChannels["chat"]?.objectFields?["headers"]
        XCTAssertEqual(headers, .object([
            "X-Name": .string("Ann"), "X-Missing": .string(""), "X-Text": .string("false"),
        ]))
    }
}
