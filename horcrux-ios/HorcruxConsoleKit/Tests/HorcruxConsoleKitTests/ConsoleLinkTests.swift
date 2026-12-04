@testable import HorcruxConsoleKit
import XCTest

final class ConsoleLinkTests: XCTestCase {
    // same cases as horcrux-desktop/src/config.rs `console_links`
    func testLinks() throws {
        XCTAssertEqual(
            try parseConsoleLink("horcrux-console://node.example:8006/vm-101?profile=gaming&user=alice"),
            ConsoleLink(node: "https://node.example:8006", vm: "vm-101", profile: "gaming", user: "alice")
        )
        let l = try parseConsoleLink("horcrux-console://[fd00::1]:8006/a_b.c/")
        XCTAssertEqual(l.node, "https://[fd00::1]:8006")
        XCTAssertEqual(l.vm, "a_b.c")
        XCTAssertEqual(try parseConsoleLink("horcrux-console://n/v?user=bob%40corp").user, "bob@corp")
        // a system container's desktop (C6)
        XCTAssertEqual(try parseConsoleLink("horcrux-console://n/ct/desk-1").vm, "ct/desk-1")
        for bad in [
            "horcrux-console://n/ct/",
            "horcrux-console://n/ct/..",
            "horcrux-console://n/ct/a.b",
            "horcrux-console://n/ct/a/b",
            "https://n/v",
            "horcrux-console://n",
            "horcrux-console://n/",
            "horcrux-console://u:p@n/v",
            "horcrux-console://n/v#x",
            "horcrux-console://n/v?password=x",
            "horcrux-console://n/v?profile=evil",
            "horcrux-console://n/v/../w",
            "horcrux-console://n/v%2F..",
            "horcrux-console://n/v?user=a%2",
            "horcrux-console://n/v?user=a%20b",
        ] {
            XCTAssertThrowsError(try parseConsoleLink(bad), bad)
        }
    }
}
