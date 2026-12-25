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
