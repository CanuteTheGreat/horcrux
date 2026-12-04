import CryptoKit
import XCTest

/// End-to-end on the Simulator against a REAL Horcrux node (ci/ios/qa-node.py: a node the runner reaches over the
/// network, a running VM, the node's own self-signed certificate):
/// - `testRealNode...`: sign in over HTTPS, confirm the fingerprint the node presents, the VM list from the node, then
///   the console through the shared Rust client core (WebRTC from the node, H.264 decoded by VideoToolbox) and input
///   that the NODE counts (its console session stats): taps, two-finger tap, keyboard, data saver, on-screen gamepad;
///   the trust decision survives a restart.
/// - `testGestures...`: the same sign-in, then the console against the in-app synthetic node, whose exact picture of
///   the app's input checks the touch model (where a tap lands, pinch is not a click, trackpad moves without clicking,
///   typed text, key bar).
/// Every check reads the receiving side (node or synthetic node), not the app's own counters.
final class HorcruxConsoleUITests: XCTestCase {
    let env = ProcessInfo.processInfo.environment

    override func setUp() { continueAfterFailure = false }

    struct QANode {
        let url: String, fp: String, user: String, password: String, vm: String
    }

    func qaNode() throws -> QANode {
        guard let url = env["HXC_QA_NODE"], let fp = env["HXC_QA_FP"], let user = env["HXC_QA_USER"],
              let pw = env["HXC_QA_PASSWORD"], let vm = env["HXC_QA_VM"]
        else { throw XCTSkip("HXC_QA_NODE/_FP/_USER/_PASSWORD/_VM not set (ci/ios/run-ui-tests.sh sets them)") }
        return QANode(url: url, fp: fp, user: user, password: pw, vm: vm)
    }

    func stats(_ app: XCUIApplication) -> [String: Any] {
        let e = app.staticTexts["hxc-stats"]
        guard e.exists, let d = e.label.data(using: .utf8),
              let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any] else { return [:] }
        return o
    }

    func node(_ app: XCUIApplication) -> [String: Any] { stats(app)["node"] as? [String: Any] ?? [:] }

    @discardableResult
    func wait(_ app: XCUIApplication, _ what: String, timeout: Double = 20, _ ok: ([String: Any]) -> Bool) -> [String: Any] {
        let end = Date().addingTimeInterval(timeout)
        var s: [String: Any] = [:]
        while Date() < end {
            s = stats(app)
            if ok(s) { return s }
            Thread.sleep(forTimeInterval: 0.25)
        }
        XCTFail("timed out waiting for \(what); last stats: \(s)")
        return s
    }

    func int(_ o: [String: Any], _ k: String) -> Int { (o[k] as? NSNumber)?.intValue ?? 0 }

    /// The Files sheet is a lazy List: rows outside the viewport are not in the accessibility tree. Scroll the sheet
    /// (down, then back up) until the element is on screen and hittable.
    @discardableResult
    func reveal(_ app: XCUIApplication, _ el: XCUIElement, timeout: Double = 10, hittable: Bool = true) -> Bool {
        func ready() -> Bool { el.exists && (!hittable || el.isHittable) }
        let sheet = app.descendants(matching: .any)["files-sheet"]
        let end = Date().addingTimeInterval(timeout)
        while Date() < end {
            if ready() { return true }
            Thread.sleep(forTimeInterval: 0.3)
        }
        for _ in 0..<6 {
            sheet.swipeUp()
            if ready() { return true }
        }
        for _ in 0..<12 {
            sheet.swipeDown()
            if ready() { return true }
        }
        if !ready() {
            for b in app.buttons.allElementsBoundByIndex { print("HXC-IOS-REVEAL-MISS \(el.identifier) sees button id=\(b.identifier) hittable=\(b.isHittable)") }
        }
        return ready()
    }

    func shot(_ name: String) {
        let a = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
    }

    /// Sign in through the connect screen; with `confirmTrust` the node's certificate is unknown to the app and the
    /// test confirms the fingerprint in the prompt (else the QA run passes the expected fingerprint).
    func signIn(_ q: QANode, transport: String?, confirmTrust: Bool, extra: [String] = []) -> XCUIApplication {
        let app = XCUIApplication()
        var args = ["-qaNode", q.url, "-qaUser", q.user, "-qaPassword", q.password]
        if let transport {
            args += ["-qaTransport", transport]
            // JSON in a launch argument is parsed as a property list by UserDefaults: the hello goes in the environment
            app.launchEnvironment["HXC_QA_HELLO"] = env["HXC_QA_HELLO"] ?? ""
        }
        args += confirmTrust ? ["-qaForgetTrust", "YES"] : ["-qaTrust", q.fp]
        // every journey starts with the data saver off: the app keeps the user's switch in UserDefaults, so the
        // synthetic-node test (which ends with it on) made the real-node test's first tap turn it OFF and the node
        // never saw a cap (the argument domain wins over the stored value for this launch)
        args += ["-dataSaver", "NO"]
        args += extra
        app.launchArguments = args
        app.launch()
        let go = app.buttons["connect-go"]
        XCTAssertTrue(go.waitForExistence(timeout: 30))
        go.tap()
        if confirmTrust {
            let alert = app.alerts["Trust this node?"]
            if !alert.waitForExistence(timeout: 30) {
                shot("00-no-trust-prompt")
                let errText = app.staticTexts["connect-error"].exists ? app.staticTexts["connect-error"].label : "(no error shown)"
                XCTFail("no trust prompt; error on screen: \(errText); tree:\n\(app.debugDescription.prefix(3000))")
                return app
            }
            let text = alert.staticTexts.allElementsBoundByIndex.map(\.label).joined(separator: " ")
            XCTAssertTrue(text.contains(q.fp), "the prompt shows the node's fingerprint \(q.fp): \(text)")
            shot("01-trust-prompt")
            alert.buttons["Trust"].firstMatch.tap()
        }
        // the VM list from the node's GET /api/vms
        let vm = app.buttons["vm-\(q.vm)"]
        if !vm.waitForExistence(timeout: 60) {
            shot("00-no-vm-list")
            let errText = app.staticTexts["connect-error"].exists ? app.staticTexts["connect-error"].label : "(no error shown)"
            let trace = app.staticTexts["connect-trace"].exists ? app.staticTexts["connect-trace"].label : "(no trace)"
            XCTFail("VM list did not show \(q.vm); error on screen: \(errText); app trace:\n\(trace)\ntree:\n\(app.debugDescription.prefix(3000))")
        }
        return app
    }

    // MARK: real node, real transport

    func testRealNodeSignInTrustConsoleAndInput() throws {
        let q = try qaNode()
        let probe = NodeProbe(q)
        try probe.login()
        // A node from before the phones-and-tablets settings sends no `hello.mobile`: the app then says so and keeps
        // touch input off (keys and gamepads still work). The full touch journey needs a node that has them.
        let nodeMobile = try probe.hasMobileSettings()
        let app = signIn(q, transport: nil, confirmTrust: true)
        shot("02-vm-list")
        app.buttons["vm-\(q.vm)"].tap()

        // the picture from the node: WebRTC through the Rust core, decoded by VideoToolbox; the node's touch settings
        // arrived in the hello
        let screen = app.descendants(matching: .any)["console-screen"]
        XCTAssertTrue(screen.waitForExistence(timeout: 20))
        let first = wait(app, "frames from the node" + (nodeMobile ? " + hello.mobile" : ""), timeout: 60) {
            int($0, "frames") >= 10 && int($0, "width") > 0 && (!nodeMobile || ($0["has_settings"] as? Bool) == true)
        }
        if !nodeMobile {
            XCTAssertTrue(app.staticTexts["console-status"].label.contains("sends no touch settings"),
                          "an older node is named as such: \(app.staticTexts["console-status"].label)")
        }
        XCTAssertEqual(first["transport"] as? String, "core", "the console runs on the Rust client core")
        XCTAssertEqual(int(first, "decode_errors"), 0, "every access unit decoded")
        let sid = first["session_id"] as? String ?? ""
        XCTAssertFalse(sid.isEmpty, "the core reports the node's session id")
        var ns = try probe.session(sid)
        XCTAssertEqual(ns["connected"] as? Bool, true, "the node sees the session connected: \(ns)")
        XCTAssertGreaterThan(int(ns, "frames_sent"), 0)
        shot("03-console")

        // tap and two-finger tap: pointer events arrive on the node (an older node: touch stays off, nothing arrives)
        let p0 = int(ns, "pointer_in")
        screen.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        if nodeMobile {
            ns = try probe.waitFor(sid, "pointer input on the node") { self.int($0, "pointer_in") > p0 }
            let p1 = int(ns, "pointer_in")
            screen.twoFingerTap()
            ns = try probe.waitFor(sid, "two-finger tap on the node") { self.int($0, "pointer_in") > p1 }
        } else {
            sleep(2)
            ns = try probe.session(sid)
            XCTAssertEqual(int(ns, "pointer_in"), p0, "no touch input to a node without touch settings")
        }

        // soft keyboard: every character is a key down + up on the node
        let k0 = int(ns, "keys_in")
        app.buttons["btn-kbd"].tap()
        sleep(1)
        app.typeText("hi")
        ns = try probe.waitFor(sid, "typed keys on the node") { self.int($0, "keys_in") >= k0 + 4 }
        shot("04-keyboard")
        app.buttons["btn-kbd"].tap()

        // data saver: the node caps the session at the hello's limit and lifts it again (its limits come from the hello)
        if nodeMobile {
            app.buttons["btn-more"].tap()
            app.buttons["btn-saver"].firstMatch.tap()
            ns = try probe.waitFor(sid, "data saver cap on the node") { self.int($0, "client_max_kbps") > 0 }
            app.buttons["btn-more"].tap()
            app.buttons["btn-saver"].firstMatch.tap()
            ns = try probe.waitFor(sid, "data saver lifted on the node") { self.int($0, "client_max_kbps") == 0 }
        }

        // on-screen gamepad (a touch control: needs the node's touch settings): the pad state reaches the node
        if nodeMobile {
            let g0 = int(ns, "gamepad_rx")
            app.buttons["btn-more"].tap()
            app.buttons["Show gamepad"].firstMatch.tap()
            let a = app.staticTexts["vp-b0"]
            XCTAssertTrue(a.waitForExistence(timeout: 5))
            shot("05-gamepad")
            a.tap()
            ns = try probe.waitFor(sid, "gamepad state on the node") { self.int($0, "gamepad_rx") > g0 }
        }

        let final = stats(app)
        // The QA node's guest (Tiny Core, no Horcrux guest tools) does not offer files: the app shows no Files button there.
        // A node whose guest has the tools would show it; the files journey itself runs against the synthetic guest.
        let out: [String: Any] = ["app": final, "node": ns, "node_mobile": nodeMobile,
                                  "files_button": app.buttons["btn-files"].exists, "hello_files": (final["files"] as? Bool) ?? false]
        if let d = try? JSONSerialization.data(withJSONObject: out, options: [.sortedKeys]) {
            print("HXC-IOS-REAL " + String(decoding: d, as: UTF8.self))
        }

        // the trust decision is in the app's Keychain: a fresh start signs in without asking again
        app.terminate()
        app.launchArguments = ["-qaNode", q.url, "-qaUser", q.user, "-qaPassword", q.password]
        app.launch()
        XCTAssertTrue(app.buttons["connect-go"].waitForExistence(timeout: 30))
        app.buttons["connect-go"].tap()
        XCTAssertTrue(app.buttons["vm-\(q.vm)"].waitForExistence(timeout: 30), "VM list after a restart")
        XCTAssertFalse(app.alerts["Trust this node?"].exists, "the node's certificate was remembered")
    }

    // MARK: gesture model against the synthetic node

    func testGesturesAgainstTheSyntheticNode() throws {
        let q = try qaNode()
        let app = signIn(q, transport: "synthetic", confirmTrust: false)
        app.buttons["vm-\(q.vm)"].tap()

        // the picture: frames decoded by VideoToolbox, the node's touch settings arrived in the hello
        let screen = app.descendants(matching: .any)["console-screen"]
        XCTAssertTrue(screen.waitForExistence(timeout: 20))
        wait(app, "frames + hello.mobile", timeout: 30) { int($0, "frames") >= 3 && ($0["has_settings"] as? Bool) == true }
        shot("03-console")

        // tap = left click at that spot
        screen.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.5)).tap()
        let afterTap = wait(app, "click on the node") { int($0["node"] as? [String: Any] ?? [:], "clicks") >= 1 }
        let ptr = (afterTap["node"] as? [String: Any])?["pointer"] as? [Int] ?? [0, 0]
        let w = int(afterTap, "width"), h = int(afterTap, "height")
        XCTAssertEqual(Double(ptr[0]), Double(w) * 0.25, accuracy: Double(w) * 0.06, "tap x lands where touched")
        // two-finger tap = right click
        screen.twoFingerTap()
        wait(app, "right click") { int($0["node"] as? [String: Any] ?? [:], "rightClicks") >= 1 }
        // the picture answered the input: input-to-picture samples
        wait(app, "input-to-picture sample") { (($0["input_to_frame_ms"] as? [Double]) ?? []).count >= 1 }

        // pinch = zoom (no click), then fit
        let clicksBefore = int(node(app), "clicks")
        screen.pinch(withScale: 2.5, velocity: 2)
        wait(app, "zoomed") { (($0["zoom"] as? NSNumber)?.doubleValue ?? 1) > 1.2 }
        XCTAssertEqual(int(node(app), "clicks"), clicksBefore, "a pinch is not a click")
        shot("04-zoomed")
        app.buttons["btn-more"].tap()
        app.buttons["Fit to screen"].firstMatch.tap()
        wait(app, "fit") { (($0["zoom"] as? NSNumber)?.doubleValue ?? 2) == 1 }

        // trackpad mode: a drag moves the pointer without clicking
        app.buttons["btn-mode"].tap()
        wait(app, "trackpad mode") { ($0["mode"] as? String) == "trackpad" }
        let p0 = (node(app)["pointer"] as? [Int]) ?? [0, 0]
        let c0 = int(node(app), "clicks")
        let from = screen.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.5))
        from.press(forDuration: 0.05, thenDragTo: screen.coordinate(withNormalizedOffset: CGVector(dx: 0.6, dy: 0.5)))
        wait(app, "pointer moved") { (($0["node"] as? [String: Any])?["pointer"] as? [Int] ?? p0)[0] > p0[0] + 20 }
        XCTAssertEqual(int(node(app), "clicks"), c0, "a trackpad move is not a click")
        app.buttons["btn-mode"].tap()

        // soft keyboard: typed text arrives as key codes
        app.buttons["btn-kbd"].tap()
        sleep(1)
        app.typeText("hi")
        wait(app, "typed text on the node") { (($0["node"] as? [String: Any])?["typed"] as? String ?? "").contains("hi") }
        if app.buttons["kb-Escape"].waitForExistence(timeout: 3) {
            app.buttons["kb-Escape"].tap()
            wait(app, "key bar Escape") { (($0["node"] as? [String: Any])?["lastKey"] as? String) == "Escape" }
        }
        shot("05-keyboard")
        app.buttons["btn-kbd"].tap()

        // data saver: the node's caps go out as ctl limits
        app.buttons["btn-more"].tap()
        app.buttons["btn-saver"].firstMatch.tap()
        wait(app, "limits on the node") {
            ((($0["node"] as? [String: Any])?["limits"] as? [String]) ?? []).contains { $0.contains("\"max_kbps\":2500") }
        }

        // on-screen gamepad: A reaches the node's pad channel
        app.buttons["btn-more"].tap()
        app.buttons["Show gamepad"].firstMatch.tap()
        let a = app.staticTexts["vp-b0"]
        XCTAssertTrue(a.waitForExistence(timeout: 5))
        shot("06-gamepad")
        a.tap()
        wait(app, "pad state on the node") { int($0["node"] as? [String: Any] ?? [:], "pads") >= 1 }

        let final = stats(app)
        if let d = try? JSONSerialization.data(withJSONObject: final, options: [.sortedKeys]) {
            print("HXC-IOS-UITEST " + String(decoding: d, as: UTF8.self))
        }
    }

    // MARK: files and the guest printer (C5), against the synthetic guest

    func testFilesSheetLight() throws { try filesJourney(dark: false) }
    func testFilesSheetDark() throws { try filesJourney(dark: true) }

    func filesJourney(dark: Bool) throws {
        let q = try qaNode()
        let mode = dark ? "dark" : "light"
        let app = signIn(q, transport: "synthetic", confirmTrust: false, extra: [
            "-AppleInterfaceStyle", dark ? "Dark" : "Light", "-qaPrintDemo", "YES", "-qaFilesUpload", "YES", "-qaNoAutoShare", "YES",
        ])
        app.buttons["vm-\(q.vm)"].tap()
        XCTAssertTrue(app.descendants(matching: .any)["console-screen"].waitForExistence(timeout: 20))
        wait(app, "hello with files", timeout: 30) { ($0["files"] as? Bool) == true }

        // the guest printed (1 s after the session starts): the notice offers Preview, Print and Share
        let notice = app.descendants(matching: .any)["print-notice"]
        XCTAssertTrue(notice.waitForExistence(timeout: 20), "print notice")
        XCTAssertTrue(app.buttons["print-preview"].exists)
        XCTAssertTrue(app.buttons["print-print"].exists)
        XCTAssertTrue(app.buttons["print-share"].exists)
        XCTAssertTrue(app.staticTexts["print-title"].label.contains("Quarterly report.pdf"), app.staticTexts["print-title"].label)
        shot("20-\(mode)-print-notice")
        let preview = app.buttons["print-preview"]
        let document = app.descendants(matching: .any)["print-preview-document"]
        let done = app.buttons["print-preview-done"]
        let dismissNotice = app.buttons["print-dismiss"]
        for attempt in 0..<2 {
            preview.tap()
            XCTAssertTrue(done.waitForExistence(timeout: 10), "the PDF preview opens with a Done button")
            XCTAssertTrue(document.waitForExistence(timeout: 10), "the saved PDF opens for viewing")
            if attempt == 0 { shot("21-\(mode)-print-preview") }
            done.tap()
            XCTAssertTrue(done.waitForNonExistence(timeout: 10), "Done closes the PDF preview")
            let backAtNotice = XCTNSPredicateExpectation(predicate: NSPredicate(format: "hittable == true"), object: preview)
            XCTAssertEqual(XCTWaiter.wait(for: [backAtNotice], timeout: 10), .completed, "print notice is actionable again")
        }
        dismissNotice.tap()
        XCTAssertTrue(notice.waitForNonExistence(timeout: 10), "the print notice is dismissed")

        // the Files sheet: only here because the hello says files
        let files = app.buttons["btn-files"]
        XCTAssertTrue(files.waitForExistence(timeout: 10), "Files button when the node offers files")
        files.tap()
        XCTAssertTrue(app.descendants(matching: .any)["files-sheet"].waitForExistence(timeout: 10))
        let docs = app.buttons["files-entry-Documents"], notes = app.buttons["files-entry-notes.txt"]
        XCTAssertTrue(docs.waitForExistence(timeout: 10), "root listing from the guest")
        XCTAssertTrue(notes.exists)
        XCTAssertLessThan(docs.frame.minY, notes.frame.minY, "folders first")
        XCTAssertTrue(app.staticTexts["files-path"].label == "Home", app.staticTexts["files-path"].label)
        // an upload (the picker's path with a generated file): the guest lists it afterwards
        let up = app.staticTexts["files-xfer-status-qa-upload.txt"]
        XCTAssertTrue(up.waitForExistence(timeout: 10))
        XCTAssertTrue(up.label.hasPrefix("Uploaded to"), up.label)
        XCTAssertTrue(app.buttons["files-entry-qa-upload.txt"].waitForExistence(timeout: 10), "the guest has the uploaded file")
        XCTAssertTrue(app.buttons["files-upload"].exists)
        shot("22-\(mode)-files-root")

        // download: saved in the app's Downloads, with Share on the row
        notes.tap()
        let saved = app.staticTexts["files-xfer-status-notes.txt"]
        XCTAssertTrue(saved.waitForExistence(timeout: 10))
        XCTAssertTrue(saved.label.hasPrefix("Saved to Downloads"), saved.label)
        let share = app.buttons["files-share-notes.txt"]
        XCTAssertTrue(share.exists)
        // a failure shows the guest's reason
        let deniedEntry = app.buttons["files-entry-denied.txt"]
        XCTAssertTrue(reveal(app, deniedEntry), "denied.txt is reachable in the listing")
        deniedEntry.tap()
        let denied = app.staticTexts["files-xfer-status-denied.txt"]
        XCTAssertTrue(denied.waitForExistence(timeout: 10))
        XCTAssertEqual(denied.label, "Permission denied")
        // progress and cancel
        let stallEntry = app.buttons["files-entry-stall-large.bin"]
        XCTAssertTrue(reveal(app, stallEntry), "stall-large.bin is reachable in the listing")
        stallEntry.tap()
        let stall = app.staticTexts["files-xfer-status-stall-large.bin"]
        XCTAssertTrue(stall.waitForExistence(timeout: 10))
        XCTAssertTrue(stall.label.contains(" of "), "progress: \(stall.label)")
        shot("23-\(mode)-files-transfers")
        let cancel = app.buttons["files-cancel-stall-large.bin"]
        XCTAssertTrue(reveal(app, cancel), "the running transfer offers Cancel")
        cancel.tap()
        reveal(app, stall)
        let end = Date().addingTimeInterval(10)
        while Date() < end, stall.label != "Cancelled" { Thread.sleep(forTimeInterval: 0.25) }
        XCTAssertEqual(stall.label, "Cancelled")

        // folders: open, up
        XCTAssertTrue(reveal(app, docs), "Documents is reachable in the listing")
        docs.tap()
        XCTAssertTrue(reveal(app, app.buttons["files-up"], hittable: false))
        XCTAssertTrue(app.buttons["files-entry-report.txt"].waitForExistence(timeout: 10))
        XCTAssertEqual(app.staticTexts["files-path"].label, "Home/Documents")
        XCTAssertTrue(app.buttons["files-up"].isEnabled)
        shot("24-\(mode)-files-folder")
        app.buttons["files-up"].tap()
        XCTAssertTrue(reveal(app, app.buttons["files-entry-notes.txt"]), "back at the root listing")
        XCTAssertTrue(reveal(app, app.buttons["files-up"], hittable: false))
        XCTAssertFalse(app.buttons["files-up"].isEnabled, "no way up from the root")

        // share sheet from the finished download (system UI: looked at, not asserted)
        if share.exists {
            share.tap()
            sleep(2)
            shot("25-\(mode)-share-sheet")
        }
        print("HXC-IOS-FILES mode=\(mode) ok")
    }

    /// A horcrux-console:// link opens the app with the node and user filled in; the password is still asked.
    func testConsoleLinkFillsTheConnectScreen() throws {
        let app = XCUIApplication()
        app.launch()
        app.open(URL(string: "horcrux-console://node.example:8006/vm-101?user=alice")!)
        let node = app.textFields["connect-node"]
        XCTAssertTrue(node.waitForExistence(timeout: 20))
        let end = Date().addingTimeInterval(10)
        while Date() < end, (node.value as? String) != "https://node.example:8006" { Thread.sleep(forTimeInterval: 0.25) }
        XCTAssertEqual(node.value as? String, "https://node.example:8006")
        XCTAssertEqual(app.textFields["connect-user"].value as? String, "alice")
        // a link with a password or another scheme's parts is refused
        app.open(URL(string: "horcrux-console://u:p@evil.example/vm")!)
        XCTAssertTrue(app.staticTexts["connect-error"].waitForExistence(timeout: 10))
    }
}

/// The node's own view of a console session (GET /api/console/<vm>/hxc/sessions), from the test runner: the same
/// pinned certificate, a separate sign-in.
final class NodeProbe: NSObject, URLSessionDelegate {
    let q: HorcruxConsoleUITests.QANode
    var token = ""
    lazy var session = URLSession(configuration: .ephemeral, delegate: self, delegateQueue: nil)

    init(_ q: HorcruxConsoleUITests.QANode) { self.q = q }

    func urlSession(_: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void)
    {
        guard let trust = challenge.protectionSpace.serverTrust,
              let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first
        else { return completionHandler(.cancelAuthenticationChallenge, nil) }
        let der = SecCertificateCopyData(leaf) as Data
        let fp = SHA256.hash(data: der).map { String(format: "%02X", $0) }.joined(separator: ":")
        if fp == q.fp { completionHandler(.useCredential, URLCredential(trust: trust)) } else { completionHandler(.cancelAuthenticationChallenge, nil) }
    }

    func request(_ method: String, _ path: String, _ body: [String: Any]? = nil) throws -> Any? {
        var r = URLRequest(url: URL(string: q.url + "/api" + path)!)
        r.httpMethod = method
        r.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if !token.isEmpty { r.setValue("Bearer " + token, forHTTPHeaderField: "Authorization") }
        if let body { r.httpBody = try JSONSerialization.data(withJSONObject: body) }
        let done = DispatchSemaphore(value: 0)
        var out: (Data?, URLResponse?, Error?) = (nil, nil, nil)
        session.dataTask(with: r) { d, resp, e in out = (d, resp, e); done.signal() }.resume()
        guard done.wait(timeout: .now() + 30) == .success else { throw NSError(domain: "probe", code: 1, userInfo: [NSLocalizedDescriptionKey: "\(path): timeout"]) }
        if let e = out.2 { throw e }
        let code = (out.1 as? HTTPURLResponse)?.statusCode ?? 0
        guard (200 ..< 300).contains(code) else { throw NSError(domain: "probe", code: code, userInfo: [NSLocalizedDescriptionKey: "\(path): HTTP \(code)"]) }
        return try out.0.flatMap { $0.isEmpty ? nil : try JSONSerialization.jsonObject(with: $0) }
    }

    func login() throws {
        let r = try request("POST", "/auth/login", ["username": q.user, "password": q.password]) as? [String: Any]
        token = (r?["ticket"] as? String) ?? (r?["token"] as? String) ?? ""
        if token.isEmpty { throw NSError(domain: "probe", code: 2, userInfo: [NSLocalizedDescriptionKey: "login without a ticket"]) }
    }

    /// Whether the node has the phones-and-tablets settings (`mobile` in GET /api/console/settings).
    func hasMobileSettings() throws -> Bool {
        let s = try request("GET", "/console/settings") as? [String: Any] ?? [:]
        return s["mobile"] is [String: Any]
    }

    /// The stats of one session of the QA VM.
    func session(_ id: String) throws -> [String: Any] {
        let vm = q.vm.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? q.vm
        let all = try request("GET", "/console/\(vm)/hxc/sessions") as? [[String: Any]] ?? []
        guard let s = all.first(where: { ($0["id"] as? String) == id }) else {
            throw NSError(domain: "probe", code: 3, userInfo: [NSLocalizedDescriptionKey: "no session \(id) on the node: \(all.map { $0["id"] ?? "?" })"])
        }
        return s["stats"] as? [String: Any] ?? [:]
    }

    func waitFor(_ id: String, _ what: String, timeout: Double = 20, _ ok: ([String: Any]) -> Bool) throws -> [String: Any] {
        let end = Date().addingTimeInterval(timeout)
        var s: [String: Any] = [:]
        while Date() < end {
            s = try session(id)
            if ok(s) { return s }
            Thread.sleep(forTimeInterval: 0.5)
        }
        XCTFail("timed out waiting for \(what) (node stats \(s))")
        return s
    }
}
