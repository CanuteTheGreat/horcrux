@testable import HorcruxConsoleKit
import XCTest

final class TouchModelTests: XCTestCase {
    var sink: RecordingSink!
    var tm: TouchModel!

    override func setUp() {
        sink = RecordingSink()
        tm = TouchModel(input: ConsoleInput(sink: sink))
        tm.settings = mobileSettings()
        tm.hello = try! JSONDecoder().decode(SessionHello.self, from: Data(#"{"profile":"desktop","input":true}"#.utf8))
        // a 640x400 view showing a 1280x800 guest: one point = two guest pixels
        tm.viewSize = Pt(640, 400)
        tm.guestSize = Pt(1280, 800)
    }

    func testNothingBeforeTheHello() {
        tm.hello = nil
        tm.touchBegan(id: 1, at: Pt(10, 10), time: 0)
        tm.touchEnded(id: 1, at: Pt(10, 10), time: 50)
        XCTAssertTrue(sink.sent.isEmpty)
    }

    func testViewOnlySessionSendsNothing() {
        tm.hello = try! JSONDecoder().decode(SessionHello.self, from: Data(#"{"profile":"desktop","input":false}"#.utf8))
        tm.touchBegan(id: 1, at: Pt(10, 10), time: 0)
        tm.touchEnded(id: 1, at: Pt(10, 10), time: 50)
        XCTAssertTrue(sink.sent.isEmpty)
    }

    func testTapClicksWhereTheFingerLands() {
        let hold = tm.touchBegan(id: 1, at: Pt(100, 50), time: 0)
        XCTAssertEqual(hold, 250)
        tm.touchMoved(id: 1, at: Pt(103, 52), time: 40) // inside the 12 pt slop
        tm.touchEnded(id: 1, at: Pt(103, 52), time: 120)
        tm.holdTimer(time: 250) // late timer after the tap: no press
        XCTAssertEqual(sink.keyLog(), ["btn0+", "btn0-"])
        XCTAssertEqual(sink.motions().first.map { [$0.0, $0.1] }, [200, 100])
        XCTAssertEqual(tm.gestures, ["tap"])
    }

    func testHoldThenMoveDrags() {
        tm.touchBegan(id: 1, at: Pt(100, 50), time: 0)
        tm.holdTimer(time: 250)
        tm.touchMoved(id: 1, at: Pt(105, 50), time: 300)
        tm.touchEnded(id: 1, at: Pt(105, 50), time: 400)
        XCTAssertEqual(sink.keyLog(), ["btn0+", "btn0-"])
        XCTAssertEqual(tm.gestures, ["hold", "drag-end"])
        XCTAssertEqual(sink.motions().last.map { [$0.0, $0.1] }, [210, 100])
    }

    func testTouchAndMoveDragsAtOnce() {
        tm.touchBegan(id: 1, at: Pt(100, 50), time: 0)
        tm.touchMoved(id: 1, at: Pt(140, 50), time: 60)
        tm.holdTimer(time: 250) // moved: the timer does nothing
        tm.touchEnded(id: 1, at: Pt(140, 50), time: 300)
        XCTAssertEqual(tm.gestures, ["drag-start", "drag-end"])
        XCTAssertEqual(sink.keyLog(), ["btn0+", "btn0-"])
    }

    func testTwoFingerTapIsARightClickAtTheMidpoint() {
        tm.touchBegan(id: 1, at: Pt(100, 100), time: 0)
        tm.touchBegan(id: 2, at: Pt(140, 100), time: 20)
        tm.touchEnded(id: 1, at: Pt(100, 100), time: 120)
        tm.touchEnded(id: 2, at: Pt(140, 100), time: 130)
        XCTAssertEqual(tm.gestures, ["right-click"])
        XCTAssertTrue(sink.keyLog().suffix(2) == ["btn2+", "btn2-"])
        XCTAssertEqual(sink.motions().last.map { [$0.0, $0.1] }, [240, 200])
    }

    func testThreeFingerTapIsAMiddleClick() {
        tm.touchBegan(id: 1, at: Pt(100, 100), time: 0)
        tm.touchBegan(id: 2, at: Pt(140, 100), time: 10)
        tm.touchBegan(id: 3, at: Pt(180, 100), time: 20)
        for id in 1 ... 3 { tm.touchEnded(id: id, at: Pt(0, 0), time: 100) }
        XCTAssertEqual(tm.gestures, ["middle-click"])
    }

    func testTwoFingerDragScrollsNaturally() {
        tm.touchBegan(id: 1, at: Pt(100, 200), time: 0)
        tm.touchBegan(id: 2, at: Pt(160, 200), time: 10)
        // fingers move up 100 pt: content follows, so the wheel scrolls down (dy +1) 100/40 = 2 steps
        tm.touchesMoved([(1, Pt(100, 100)), (2, Pt(160, 100))], time: 50)
        tm.touchEnded(id: 1, at: Pt(100, 100), time: 400)
        tm.touchEnded(id: 2, at: Pt(160, 100), time: 400)
        XCTAssertEqual(sink.keyLog().filter { $0.hasPrefix("wheel") }, ["wheel:0,1", "wheel:0,1"])
        XCTAssertEqual(tm.gestures.first, "scroll-start")
        XCTAssertFalse(tm.gestures.contains("right-click"))
    }

    func testPinchZoomsAroundTheFingersAndTapsFollow() {
        tm.touchBegan(id: 1, at: Pt(300, 200), time: 0)
        tm.touchBegan(id: 2, at: Pt(340, 200), time: 10)
        tm.touchesMoved([(1, Pt(280, 200)), (2, Pt(360, 200))], time: 50) // distance 40 -> 80: zoom 2
        tm.touchEnded(id: 1, at: Pt(280, 200), time: 300)
        tm.touchEnded(id: 2, at: Pt(360, 200), time: 300)
        XCTAssertEqual(tm.zoom, 2, accuracy: 1e-9)
        XCTAssertEqual(tm.gestures, ["pinch-start", "pinch-end"])
        // the content under the midpoint (320, 200) stays there: guest (640, 400)
        sink.clear()
        tm.touchBegan(id: 3, at: Pt(320, 200), time: 1000)
        tm.touchEnded(id: 3, at: Pt(320, 200), time: 1050)
        XCTAssertEqual(sink.motions().first.map { [$0.0, $0.1] }, [640, 400])
        // zoom is capped by the node's max_zoom_pct
        tm.setZoom(9)
        XCTAssertEqual(tm.zoom, 4)
        tm.fitToScreen()
        XCTAssertEqual(tm.zoom, 1)
        XCTAssertEqual(tm.tx, 0)
    }

    func testTrackpadModeMovesThePointerAndTapsClickThere() {
        tm.setMode(.trackpad)
        XCTAssertEqual(tm.cursor, Pt(640, 400))
        tm.touchBegan(id: 1, at: Pt(100, 100), time: 0)
        tm.touchMoved(id: 1, at: Pt(120, 100), time: 30) // 20 pt * 1.5 speed / 0.5 scale = 60 px
        tm.touchEnded(id: 1, at: Pt(120, 100), time: 80)
        XCTAssertEqual(tm.cursor, Pt(700, 400))
        XCTAssertTrue(sink.keyLog().isEmpty, "a move is not a click")
        tm.touchBegan(id: 1, at: Pt(10, 10), time: 1000)
        tm.touchEnded(id: 1, at: Pt(10, 10), time: 1050)
        XCTAssertEqual(sink.keyLog(), ["btn0+", "btn0-"])
        XCTAssertEqual(sink.motions().last.map { [$0.0, $0.1] }, [700, 400])
        // tap, then touch and move within double_tap_ms = drag with the button held
        sink.clear()
        tm.touchBegan(id: 1, at: Pt(10, 10), time: 1200)
        tm.touchMoved(id: 1, at: Pt(40, 10), time: 1250)
        tm.touchEnded(id: 1, at: Pt(40, 10), time: 1400)
        XCTAssertEqual(sink.keyLog(), ["btn0+", "btn0-"])
        XCTAssertEqual(tm.gestures.suffix(2), ["drag-start", "drag-end"])
    }

    func testRelativePointerInGamingProfile() {
        tm.hello = try! JSONDecoder().decode(SessionHello.self, from: Data(#"{"profile":"gaming","relative":true}"#.utf8))
        tm.screenScale = 2
        tm.setMode(.trackpad)
        tm.touchBegan(id: 1, at: Pt(100, 100), time: 0)
        tm.touchMoved(id: 1, at: Pt(120, 110), time: 30)
        let m = sink.motions()
        XCTAssertEqual(m.last?.2, 2, "relative motion")
        XCTAssertEqual(m.last.map { [$0.0, $0.1] }, [60, 30]) // (20, 10) * 1.5 * 2
    }

    func testLetterboxedGuestMapsInsideThePicture() {
        tm.viewSize = Pt(400, 400) // a square view: 1280x800 is fitted 400x250, 75 pt bars above and below
        tm.touchBegan(id: 1, at: Pt(200, 75), time: 0)
        tm.touchEnded(id: 1, at: Pt(200, 75), time: 30)
        XCTAssertEqual(sink.motions().first.map { [$0.0, $0.1] }, [640, 0])
        sink.clear()
        tm.touchBegan(id: 1, at: Pt(10, 395), time: 100) // in the bar: clamped to the screen's edge
        tm.touchEnded(id: 1, at: Pt(10, 395), time: 130)
        XCTAssertEqual(sink.motions().first.map { [$0.0, $0.1] }, [32, 799])
    }
}
