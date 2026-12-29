@testable import AutoMobilePrototypeAgentCore
import XCTest

/// Media from a URL (#4078), answered by a scripted client.
@MainActor
final class PrototypeRemoteMediaTests: XCTestCase {
    private actor Client: PrototypeHttpClient {
        private(set) var asked: [PrototypeHttpRequest] = []
        private var answers: [Result<PrototypeHttpResponse, PrototypeHttpFailure>]

        init(_ answers: [Result<PrototypeHttpResponse, PrototypeHttpFailure>]) { self.answers = answers }

        func perform(_ request: PrototypeHttpRequest) async throws -> PrototypeHttpResponse {
            asked.append(request)
            return try (answers.count > 1 ? answers.removeFirst() : answers[0]).get()
        }
    }

    private static let mp4 = Data([0, 0, 0, 24]) + Data("ftypisom".utf8)
    private var directory = URL(fileURLWithPath: "/")

    override func setUp() async throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent("simee-remote-\(UUID().uuidString)")
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: directory) }

    private func response(
        _ body: Data = mp4, status: Int = 200, type: String = "application/octet-stream"
    ) -> Result<PrototypeHttpResponse, PrototypeHttpFailure> {
        .success(.init(status: status, headers: ["content-type": type], body: body, durationMs: 1))
    }

    private func names() -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
    }

    func testAFileIsDownloadedOnceUnderTheImageRulesAndNamedByNoURL() async throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data([9]).write(to: directory.appendingPathComponent("left"))
        let client = Client([response(), response(type: "video/webm; codecs=vp9")])
        let media = PrototypeRemoteMediaFiles(client: client, directory: directory)
        let file = try await media.fetch("https://clips.example/secret.mp4")
        XCTAssertEqual(file.mimeType, "video/mp4")
        XCTAssertEqual(try Data(contentsOf: file.url), Self.mp4)
        let again = try await media.fetch("https://clips.example/secret.mp4")
        XCTAssertEqual(again, file)
        XCTAssertEqual(names(), [file.url.lastPathComponent], "What an earlier process left is gone")
        XCTAssertFalse(file.url.path.contains("secret"))
        let other = try await media.fetch("https://clips.example/b")
        XCTAssertEqual(other.mimeType, "video/webm")
        let asked = await client.asked
        XCTAssertEqual(asked.map(\.url), ["https://clips.example/secret.mp4", "https://clips.example/b"])
        XCTAssertTrue(asked.allSatisfy { $0.isRemoteImage && $0.maxResponseBytes == PrototypeMediaFiles.maxBytes })
    }

    func testTheFileUsedLongestAgoGoesFirst() async throws {
        let media = PrototypeRemoteMediaFiles(client: Client([response()]), directory: directory, maxFiles: 2)
        let first = try await media.fetch("https://clips.example/a")
        let second = try await media.fetch("https://clips.example/b")
        _ = try await media.fetch("https://clips.example/a")
        _ = try await media.fetch("https://clips.example/c")
        XCTAssertTrue(names().contains(first.url.lastPathComponent))
        XCTAssertFalse(names().contains(second.url.lastPathComponent))
    }

    func testAFailureSaysWhyWithoutTheURL() async throws {
        func failure(_ code: PrototypeRequestErrorCode) -> Result<PrototypeHttpResponse, PrototypeHttpFailure> {
            .failure(.init(error: .init(code, "https://clips.example/secret.mp4"), durationMs: 1))
        }
        for (answer, code, words) in [
            (failure(.blockedDestination), PrototypeMediaError.blockedEgress, "https URL on a public address"),
            (failure(.tooLarge), .network, "more than 67108864 bytes"),
            (failure(.timeout), .network, "too long"),
            (response(status: 404), .network, "answered 404"),
        ] {
            let media = PrototypeRemoteMediaFiles(client: Client([answer]), directory: directory)
            do {
                _ = try await media.fetch("https://clips.example/secret.mp4")
                XCTFail(words)
            } catch let failed as PrototypeRemoteMediaFailure {
                XCTAssertEqual(failed.code, code)
                XCTAssertTrue(failed.note.contains(words), failed.note)
                XCTAssertFalse(failed.note.contains("secret"))
            }
        }
        XCTAssertEqual(names(), [])
    }
}
