import XCTest
@testable import CaptionFlow

final class SharedContractTests: XCTestCase {
    private func fixture(_ name: String) throws -> Any {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        return try JSONSerialization.jsonObject(with: Data(contentsOf: root.appendingPathComponent("docs/fixtures/\(name).json")))
    }

    func testRevisions() throws {
        let events = try XCTUnwrap(try fixture("session") as? [[String: Any]])
        var doc = LiveCaptionDocument()
        var visible = [String]()
        for event in events where event["type"] as? String == "source" {
            doc.update(try XCTUnwrap(event["text"] as? String), id: try XCTUnwrap(event["caption_id"] as? String),
                       revision: try XCTUnwrap(event["revision"] as? Int), final: try XCTUnwrap(event["final"] as? Bool))
            visible.append(doc.tokens.map(\.text).joined())
        }
        XCTAssertEqual(visible, ["A", "A", "C…"])
    }

    func testSessionContinuity() {
        var stream = WorkerEventStream()
        XCTAssertTrue(stream.accept(["type": "ready"]))
        XCTAssertTrue(stream.finished)
        let ready: [String: Any] = ["type": "ready", "sequence": 1, "session_id": "a", "elapsed_ms": 3]
        XCTAssertTrue(stream.accept(ready))
        XCTAssertFalse(stream.finished)
        XCTAssertFalse(stream.accept(ready))
        XCTAssertFalse(stream.accept(["type": "session_completed", "sequence": 2, "session_id": "b", "elapsed_ms": 5]))
        XCTAssertTrue(stream.accept(["type": "session_completed", "sequence": 2, "session_id": "a", "elapsed_ms": 5]))
        XCTAssertTrue(stream.finished)
        XCTAssertFalse(stream.accept(ready))
    }

    func testSharedDiagnostic() throws {
        let body = CommunitySupport.diagnosticBody("startup", version: "test", hardware: ["os": "Darwin", "logical_cores": 4], error: nil)
        XCTAssertEqual(body as NSDictionary, try fixture("diagnostic") as? NSDictionary)
    }
}
