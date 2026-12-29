import Foundation
import StoreKitTest
import XCTest

// Keep both simulator variants on the same price list, with distinct product namespaces.
enum MapleTestCatalog: String {
    case standard = "cloud.opensecret.maple"
    case dev = "cloud.opensecret.maple.dev"

    static func selected() throws -> Self {
        let id = ProcessInfo.processInfo.environment["MAPLE_TEST_BUNDLE_ID"] ?? Self.standard.rawValue
        return try XCTUnwrap(Self(rawValue: id), "Unknown simulator bundle")
    }

    func session(for test: XCTestCase) throws -> SKTestSession {
        let source = try XCTUnwrap(Bundle(for: type(of: test)).url(forResource: "Maple", withExtension: "storekit"))
        if self == .standard { return try SKTestSession(contentsOf: source) }

        let file = FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID()).storekit")
        test.addTeardownBlock { try? FileManager.default.removeItem(at: file) }
        try String(contentsOf: source, encoding: .utf8)
            .replacingOccurrences(of: Self.standard.rawValue + ".", with: rawValue + ".")
            .write(to: file, atomically: true, encoding: .utf8)
        return try SKTestSession(contentsOf: file)
    }
}
