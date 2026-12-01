@testable import HorcruxConsoleKit
import XCTest

final class KeyboardTests: XCTestCase {
    func testTypingUsesShiftForUpperCaseAndSymbols() {
        let s = RecordingSink()
        let k = SoftKeyboard(input: ConsoleInput(sink: s))
        k.type("Hi!")
        XCTAssertEqual(s.keyLog(), [
            "down:ShiftLeft", "down:KeyH", "up:KeyH", "up:ShiftLeft",
            "down:KeyI", "up:KeyI",
            "down:ShiftLeft", "down:Digit1", "up:Digit1", "up:ShiftLeft",
        ])
        XCTAssertEqual(k.typed, 3)
    }

    func testSmartPunctuationAndUnmapped() {
        let s = RecordingSink()
        let k = SoftKeyboard(input: ConsoleInput(sink: s))
        k.type("\u{2019}\u{00e9}")
        XCTAssertEqual(s.keyLog(), ["down:Quote", "up:Quote"])
        XCTAssertEqual(k.unmapped, 1)
    }

    func testStickyModifiers() {
        let s = RecordingSink()
        let k = SoftKeyboard(input: ConsoleInput(sink: s))
        k.keyBarTap("ControlLeft") // once
        k.type("c") // Ctrl+C, then Ctrl released
        XCTAssertEqual(s.keyLog(), ["down:ControlLeft", "down:KeyC", "up:KeyC", "up:ControlLeft"])
        s.clear()
        k.keyBarTap("ShiftLeft")
        k.keyBarTap("ShiftLeft") // locked
        k.type("ab")
        XCTAssertEqual(s.keyLog(), ["down:ShiftLeft", "down:KeyA", "up:KeyA", "down:KeyB", "up:KeyB"],
                       "locked Shift stays down and typed capitals do not add another Shift")
        k.keyBarTap("ShiftLeft") // off
        XCTAssertEqual(s.keyLog().last, "up:ShiftLeft")
        XCTAssertTrue(k.mods.isEmpty)
        s.clear()
        k.keyBarTap("cad")
        XCTAssertEqual(s.keyLog().count, 6)
        k.keyBarTap("F5")
        XCTAssertEqual(s.keyLog().suffix(2), ["down:F5", "up:F5"])
    }

    func testBackspaceAndHardwareKeys() {
        let s = RecordingSink()
        let k = SoftKeyboard(input: ConsoleInput(sink: s))
        k.backspace()
        XCTAssertTrue(k.hardwareKey(hidUsage: 0x04, down: true)) // a
        XCTAssertTrue(k.hardwareKey(hidUsage: 0xE0, down: true)) // left control
        XCTAssertTrue(k.hardwareKey(hidUsage: 0x27, down: true)) // 0
        XCTAssertTrue(k.hardwareKey(hidUsage: 0x45, down: true)) // F12
        XCTAssertTrue(k.hardwareKey(hidUsage: 0x62, down: true)) // keypad 0
        XCTAssertFalse(k.hardwareKey(hidUsage: 0x00, down: true))
        XCTAssertEqual(s.keyLog(), ["down:Backspace", "up:Backspace", "down:KeyA", "down:ControlLeft", "down:Digit0",
                                    "down:F12", "down:Numpad0"])
    }

    func testKeyBarHasTheWebClientsKeys() {
        let codes = KeyMap.keyBar.map(\.code)
        XCTAssertEqual(codes.first, "Escape")
        XCTAssertEqual(codes.last, "cad")
        XCTAssertTrue(codes.contains("F12"))
        XCTAssertEqual(codes.count, 31)
    }
}

final class DataSaverTests: XCTestCase {
    func testDecision() {
        let cell = NetworkPath(isExpensive: true, isConstrained: false)
        let wifi = NetworkPath(isExpensive: false, isConstrained: false)
        let low = NetworkPath(isExpensive: false, isConstrained: true)
        XCTAssertEqual(DataSaver.decide(setting: .auto, user: nil, path: cell).on, true)
        XCTAssertEqual(DataSaver.decide(setting: .auto, user: nil, path: low).why, "Low Data Mode")
        XCTAssertEqual(DataSaver.decide(setting: .auto, user: nil, path: wifi).on, false)
        XCTAssertEqual(DataSaver.decide(setting: .on, user: nil, path: wifi).on, true)
        XCTAssertEqual(DataSaver.decide(setting: .off, user: nil, path: cell).on, false)
        XCTAssertEqual(DataSaver.decide(setting: .off, user: true, path: wifi).on, true)
    }

    func testLimitsSentOnlyOnChangeWithNodeValues() {
        let s = RecordingSink()
        let d = DataSaver(sink: s)
        let st = mobileSettings { $0["data_saver_max_kbps"] = 1200; $0["data_saver_max_fps"] = 24 }
        let wifi = NetworkPath(isExpensive: false, isConstrained: false)
        let cell = NetworkPath(isExpensive: true, isConstrained: false)
        d.apply(settings: nil, user: nil, path: cell) // no hello yet: nothing
        d.apply(settings: st, user: nil, path: wifi) // off and never on: nothing to lift
        XCTAssertTrue(s.sent.isEmpty)
        d.apply(settings: st, user: nil, path: cell)
        d.apply(settings: st, user: nil, path: cell) // unchanged
        d.apply(settings: st, user: nil, path: wifi)
        XCTAssertEqual(s.texts(.ctl), [Ctl.limits(maxKbps: 1200, maxFps: 24), Ctl.limits(maxKbps: 0, maxFps: 0)])
    }
}

final class NodeAPITests: XCTestCase {
    func testBaseURL() throws {
        XCTAssertEqual(try NodeAPI.baseURL("node").absoluteString, "https://node:8006")
        XCTAssertEqual(try NodeAPI.baseURL(" https://node.example:443/ ").absoluteString, "https://node.example:443")
        XCTAssertEqual(try NodeAPI.baseURL("10.0.0.5:9000").absoluteString, "https://10.0.0.5:9000")
        XCTAssertEqual(try NodeAPI.baseURL("[fd00::1]").absoluteString, "https://[fd00::1]:8006")
        XCTAssertThrowsError(try NodeAPI.baseURL("http://node"))
        XCTAssertThrowsError(try NodeAPI.baseURL(""))
        XCTAssertThrowsError(try NodeAPI.baseURL("https://u:p@node"))
        XCTAssertThrowsError(try NodeAPI.baseURL("https://node/x"))
        XCTAssertEqual(NodeAPI.trustKey(try NodeAPI.baseURL("node")), "node:8006")
    }

    func testRequests() throws {
        let b = try NodeAPI.baseURL("node")
        let r = NodeAPI.loginRequest(b, user: "alice", password: "pw")
        XCTAssertEqual(r.url?.absoluteString, "https://node:8006/api/auth/login")
        XCTAssertEqual(r.httpMethod, "POST")
        let body = try JSONSerialization.jsonObject(with: r.httpBody!) as! [String: String]
        XCTAssertEqual(body, ["username": "alice", "password": "pw"])
        let v = NodeAPI.request(b, "GET", "/vms", token: "T")
        XCTAssertEqual(v.value(forHTTPHeaderField: "Authorization"), "Bearer T")
    }

    func testLoginAnswers() throws {
        XCTAssertEqual(try NodeAPI.parseLogin(status: 200, data: Data(#"{"ticket":"abc","username":"alice","csrf_token":"x","roles":[]}"#.utf8)),
                       .signedIn(ticket: "abc", username: "alice"))
        XCTAssertEqual(try NodeAPI.parseLogin(status: 200, data: Data(#"{"tfa_required":true,"ticket":"ch","username":"alice","methods":["totp","recovery"]}"#.utf8)),
                       .needsSecondFactor(challenge: "ch", methods: ["totp", "recovery"]))
        XCTAssertThrowsError(try NodeAPI.parseLogin(status: 401, data: Data(#"{"error":"Authentication failed"}"#.utf8))) { e in
            XCTAssertEqual(e as? NodeError, .refused(status: 401, message: "Authentication failed"))
        }
        XCTAssertThrowsError(try NodeAPI.parseLogin(status: 200, data: Data("{}".utf8)))
    }

    func testVmListAndStatus() throws {
        let vms = try NodeAPI.parseVms(status: 200, data: Data(#"[{"id":"vm-1","name":"win11","hypervisor":"qemu","memory":8192,"cpus":4,"disk_size":64,"status":"running","disks":[]},{"id":"vm-2","name":"db","status":"stopped"}]"#.utf8))
        XCTAssertEqual(vms.map(\.name), ["win11", "db"])
        XCTAssertTrue(vms[0].running)
        XCTAssertFalse(vms[1].running)
        let st = try NodeAPI.parseConsoleStatus(status: 200, data: Data(#"{"available":false,"reason":"VM is not running"}"#.utf8))
        XCTAssertEqual(st, ConsoleStatus(available: false, reason: "VM is not running"))
    }

    func testFingerprints() {
        let d: [UInt8] = Array(0 ..< 32)
        let f = NodeAPI.formatFingerprint(d)
        XCTAssertTrue(f.hasPrefix("00:01:02"))
        XCTAssertEqual(f.count, 95)
        XCTAssertEqual(NodeAPI.normalizeFingerprint(f.lowercased()), f)
        XCTAssertEqual(NodeAPI.normalizeFingerprint(f.replacingOccurrences(of: ":", with: "")), f)
        XCTAssertNil(NodeAPI.normalizeFingerprint("00:01"))
        XCTAssertNil(NodeAPI.normalizeFingerprint(String(repeating: "zz", count: 32)))
    }
}

final class H264Tests: XCTestCase {
    func testNalSplitAndAvccRoundTrip() {
        let sps = Data([0x67, 0x42, 0x00, 0x1F]), pps = Data([0x68, 0xCE, 0x3C, 0x80]), idr = Data([0x65, 0x88, 0x84, 0x00, 0x00, 0x03])
        var annexB = Data([0, 0, 0, 1]) + sps
        annexB += Data([0, 0, 1]) + pps // a 3-byte start code too
        annexB += Data([0, 0, 0, 1]) + idr
        let nals = H264.nalUnits(annexB)
        XCTAssertEqual(nals, [sps, pps, idr])
        XCTAssertEqual(nals.map(H264.type), [7, 8, 5])
        let avcc = H264.avcc(nals)
        XCTAssertEqual(avcc.prefix(4), Data([0, 0, 0, 4]))
        XCTAssertEqual(H264.nalUnits(H264.annexB(fromAVCC: avcc)), nals)
        XCTAssertEqual(H264.nalUnits(Data([0, 0, 1])), [])
    }
}

final class SessionTests: XCTestCase {
    func testHelloConfiguresInputAndSaver() {
        let s = RecordingSink()
        var now = 1000.0
        let sess = ConsoleSession(sink: s, clock: { now })
        sess.setPath(NetworkPath(isExpensive: true, isConstrained: false))
        XCTAssertTrue(s.sent.isEmpty, "nothing before the hello")
        sess.handleCtl(helloText { o in
            var m = o["mobile"] as! [String: Any]
            m["touch_mode"] = "trackpad"
            o["mobile"] = m
        })
        XCTAssertEqual(sess.touch.mode, .trackpad, "the node's touch mode")
        XCTAssertEqual(sess.guest, Pt(1280, 800))
        XCTAssertEqual(s.texts(.ctl), [Ctl.limits(maxKbps: 2500, maxFps: 30)], "cellular: the node's caps")
        sess.setUserTouchMode(.touch)
        sess.handleCtl(helloText()) // reconnect: the user's choice wins
        XCTAssertEqual(sess.touch.mode, .touch)
        // ping / pong RTT
        s.clear()
        sess.tick()
        XCTAssertEqual(s.texts(.ctl), [Ctl.ping(id: 1)])
        now += 12
        sess.handleCtl(#"{"t":"pong","id":1}"#)
        XCTAssertEqual(sess.rttMs, 12)
        // input-to-picture: a key, then a changed frame 40 ms later
        s.clear()
        sess.input.tapKey("KeyA")
        now += 40
        sess.frameDecoded(changed: false)
        sess.frameDecoded(changed: true)
        XCTAssertEqual(sess.inputToFrameMs, [40])
        XCTAssertEqual(sess.framesDecoded, 2)
        XCTAssertTrue(s.texts(.ctl).last!.contains(#""input_to_frame_ms":40"#))
        sess.handleCtl(#"{"t":"layout","width":1920,"height":1080}"#)
        XCTAssertEqual(sess.touch.guestSize, Pt(1920, 1080))
        sess.handleCtl(#"{"t":"error","message":"VM stopped"}"#)
        XCTAssertEqual(sess.lastError, "VM stopped")
    }
}
