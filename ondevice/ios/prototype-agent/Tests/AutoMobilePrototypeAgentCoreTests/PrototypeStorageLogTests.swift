@testable import AutoMobilePrototypeAgentCore
import XCTest

final class PrototypeStorageLogTests: XCTestCase {
    private static let secret = "tok-private-4059"

    private final class Store: PrototypeStorageStore {
        var record: PrototypeStoredValues?
        var failure: (any Error)?

        func load(id _: String) throws -> PrototypeStoredValues? {
            if let failure { throw failure }
            return record
        }

        func save(_ stored: PrototypeStoredValues, id _: String) throws {
            if let failure { throw failure }
            record = stored
        }

        func delete(id _: String) throws {
            if let failure { throw failure }
            record = nil
        }
    }

    private let store = Store()

    private func coordinator(_ log: @escaping (String) -> Void) -> PrototypeStorageCoordinator {
        PrototypeStorageCoordinator(store: store, clock: ManualClock(), log: log)
    }

    private func spec() throws -> PrototypeSpec {
        try decodeSpec("""
        {"id":"vault","window":{"placement":{"type":"fullscreen"}},"state":{"token":""},"data":{"rows":[]},
         "storage":{"version":1,"keys":["data:/rows","state:token"]},
         "root":{"type":"column","repeat":{"items":{"path":"/rows"},"as":"row","key":"label",
           "derive":{"label":{"of":{"item":"amount"},"format":{"number":{}}}}},"children":[
           {"type":"text","text":"{row.label}"}]}}
        """)
    }

    func testStoredDataThatDoesNotFitIsLoggedWithoutItsValues() throws {
        // Two rows with one derived key: the rebuild refuses them, and its error quotes the key.
        let row = JSONValue.object(["amount": .number(437)])
        store.record = PrototypeStoredValues(version: 1, values: ["data:/rows": .array([row, row])])
        var logs: [String] = []
        let prepared = try coordinator { logs.append($0) }.prepare(spec())
        XCTAssertEqual(prepared.dropped, [PrototypeStorageDrop(key: "data:/rows", reason: .mismatch)])
        XCTAssertEqual(logs.count, 1)
        let line = try XCTUnwrap(logs.first)
        XCTAssertTrue(line.hasPrefix("stored data for vault does not fit the spec: "), line)
        XCTAssertFalse(line.contains("437"), line)
    }

    func testAStoreErrorIsLoggedWithoutTheValueItNames() throws {
        store.failure = EncodingError.invalidValue(
            Self.secret, .init(codingPath: [], debugDescription: "cannot encode \(Self.secret)")
        )
        var logs: [String] = []
        let storage = coordinator { logs.append($0) }
        // Unreadable, not removable, then not writable.
        var session = PrototypeSession()
        let prepared = try storage.prepare(spec())
        session.show(prepared.spec, restoredState: prepared.state)
        _ = try session.run(decodeActions(#"[{"type":"setState","key":"token","value":"x"}]"#))
        storage.sessionChanged(session)
        storage.flush()
        XCTAssertThrowsError(try storage.clear(id: "vault"))
        XCTAssertEqual(logs.count, 4, "\(logs)")
        XCTAssertFalse(logs.contains { $0.contains(Self.secret) }, "\(logs)")
    }
}
