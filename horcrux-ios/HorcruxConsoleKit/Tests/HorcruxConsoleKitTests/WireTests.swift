@testable import HorcruxConsoleKit
import XCTest

final class WireTests: XCTestCase {
    func testMotionBytesMatchTheWebClient() {
        // client.html: setUint8(0, kind); setUint32(1, seq, LE); setInt32(5, x, LE); setInt32(9, y, LE)
        let d = ConsoleInput.motionBytes(kind: 1, seq: 0x0102_0304, x: 640, y: -2)
        XCTAssertEqual([UInt8](d), [1, 4, 3, 2, 1, 0x80, 2, 0, 0, 0xFE, 0xFF, 0xFF, 0xFF])
    }

    func testKeysAndButtons() {
        let s = RecordingSink()
        let i = ConsoleInput(sink: s)
        i.tapKey("KeyA")
        i.click(.right, at: (10, 20))
        i.wheel(dx: 0, dy: -1)
        XCTAssertEqual(s.keyLog(), ["down:KeyA", "up:KeyA", "btn2+", "btn2-", "wheel:0,-1"])
        XCTAssertEqual(s.motions().map { [$0.0, $0.1] }, [[10, 20]])
        XCTAssertEqual(s.texts(.keys)[0], #"{"code":"KeyA","t":"down"}"#)
        XCTAssertEqual(i.seq, 1)
    }

    func testCtrlAltDel() {
        let s = RecordingSink()
        ConsoleInput(sink: s).ctrlAltDel()
        XCTAssertEqual(s.keyLog(), ["down:ControlLeft", "down:AltLeft", "down:Delete", "up:Delete", "up:AltLeft",
                                    "up:ControlLeft"])
    }

    func testPadBytesMatchTheWebClient() {
        var p = PadState(index: 1)
        p.set(button: 0, pressed: true) // A
        p.set(button: 7, pressed: true, value: 0.5) // RT half
        p.set(button: 16, pressed: true) // Guide
        p.axes = [1, -1, 0.5, 0]
        let b = [UInt8](p.bytes())
        XCTAssertEqual(b.count, 16)
        XCTAssertEqual(b[0], 1)
        let bits = UInt32(b[1]) | UInt32(b[2]) << 8 | UInt32(b[3]) << 16 | UInt32(b[4]) << 24
        XCTAssertEqual(bits, 1 | 1 << 7 | 1 << 16)
        let ax = { (o: Int) in Int16(bitPattern: UInt16(b[o]) | UInt16(b[o + 1]) << 8) }
        XCTAssertEqual([ax(5), ax(7), ax(9), ax(11)], [32767, -32767, 16384, 0])
        XCTAssertEqual(b[13], 0)
        XCTAssertEqual(b[14], 128)
        let st = PadState.stick(dx: 30, dy: 40, radius: 25)
        XCTAssertEqual(st.x, 0.6, accuracy: 1e-9)
        XCTAssertEqual(st.y, 0.8, accuracy: 1e-9)
    }

    func testVirtualPadVisibility() {
        let gaming = try! JSONDecoder().decode(SessionHello.self, from: Data(#"{"profile":"gaming","gamepad":true}"#.utf8))
        let desktop = try! JSONDecoder().decode(SessionHello.self, from: Data(#"{"profile":"desktop","gamepad":true}"#.utf8))
        XCTAssertTrue(virtualGamepadVisible(setting: .auto, userChoice: nil, hello: gaming, physicalPads: 0))
        XCTAssertFalse(virtualGamepadVisible(setting: .auto, userChoice: nil, hello: gaming, physicalPads: 1))
        XCTAssertFalse(virtualGamepadVisible(setting: .auto, userChoice: nil, hello: desktop, physicalPads: 0))
        XCTAssertTrue(virtualGamepadVisible(setting: .on, userChoice: nil, hello: desktop, physicalPads: 2))
        XCTAssertTrue(virtualGamepadVisible(setting: .off, userChoice: true, hello: nil, physicalPads: 0))
        XCTAssertEqual(freePadIndex(used: [0, 1]), 2)
        XCTAssertEqual(freePadIndex(used: [0, 1, 2, 3]), 3)
    }

    func testHelloCarriesTheNodesMobileSettings() {
        guard case let .hello(h)? = CtlMessage.parse(helloText()) else { return XCTFail("no hello") }
        XCTAssertEqual(h.codec, "h264")
        XCTAssertEqual(h.width, 1280)
        XCTAssertEqual(h.mobile?.tapMaxMs, 250)
        XCTAssertEqual(h.mobile?.touchMode, .touch)
        XCTAssertEqual(h.mobile?.dataSaver, .auto)
        XCTAssertFalse(h.viewOnly)
        // an older node without `mobile`: the hello still parses, touch stays off (no settings)
        guard case let .hello(old)? = CtlMessage.parse(#"{"t":"hello","profile":"desktop"}"#) else { return XCTFail() }
        XCTAssertNil(old.mobile)
    }

    func testMobileResizeRequiresAnInteractiveCapableSession() {
        let sink = RecordingSink()
        let session = ConsoleSession(sink: sink, clock: { 0 })
        session.requestResize(widthPx: 601, heightPx: 801)
        session.handleCtl(#"{"t":"hello","input":false,"resize":true}"#)
        session.requestResize(widthPx: 601, heightPx: 801)
        XCTAssertTrue(sink.texts(.ctl).filter { $0.contains("resize") }.isEmpty)

        session.handleCtl(#"{"t":"hello","input":true,"resize":true,"files":true,"clipboard":true}"#)
        XCTAssertEqual(session.hello?.files, true)
        XCTAssertEqual(session.hello?.clipboard, true)
        session.requestResize(widthPx: 63, heightPx: 801)
        session.requestResize(widthPx: 601, heightPx: 801)
        XCTAssertEqual(sink.texts(.ctl).filter { $0.contains("resize") }, [Ctl.resize(width: 600, height: 800)])
    }

    func testClipboardTextKeepsLineBreaksAndUnicode() {
        let sink = RecordingSink()
        ConsoleInput(sink: sink).clipboard("Hi θ\nGuest")
        let json = try? JSONSerialization.jsonObject(with: Data(sink.texts(.clip)[0].utf8)) as? [String: String]
        XCTAssertEqual(json?["text"], "Hi θ\nGuest")
    }

    func testOtherCtl() {
        XCTAssertEqual(CtlMessage.parse(#"{"t":"layout","width":1920,"height":1080}"#), .layout(width: 1920, height: 1080))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"pong","id":7}"#), .pong(id: 7))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"error","message":"no"}"#), .error("no"))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"timing"}"#), .other("timing"))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"reconnecting","reason":"connection lost"}"#), .reconnecting("connection lost"))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"resumed","session":"s2","node":"node3"}"#), .resumed(node: "node3"))
        XCTAssertEqual(CtlMessage.parse(#"{"t":"resumed","node":""}"#), .resumed(node: nil))
        XCTAssertNil(CtlMessage.parse("nonsense"))
        XCTAssertEqual(Ctl.limits(maxKbps: 2500, maxFps: 30), #"{"max_fps":30,"max_kbps":2500,"t":"limits"}"#)
    }
}
