import Foundation

/// A point in the console view's coordinate space (UIKit points, the same unit as the web client's CSS pixels).
public struct Pt: Equatable, Sendable {
    public var x: Double, y: Double
    public init(_ x: Double, _ y: Double) { self.x = x; self.y = y }
}

/// The touch model of the web client (client.html, phase C7), shared so the app behaves exactly like the browser:
///   touch mode:    tap = click there; touch and hold, or touch and move = drag (button held);
///   trackpad mode: move = pointer; tap = click at the pointer; tap, then touch and move = drag;
///   both:          two-finger tap = right click, two-finger drag = scroll (natural direction), pinch = zoom and pan,
///                  three-finger tap = middle click.
/// Every threshold comes from the node (`hello.mobile`). Times are milliseconds; the view feeds raw touches and calls
/// `holdTimer` at the deadline `touchBegan` returns.
public final class TouchModel {
    public let input: ConsoleInput
    public var settings: MobileSettings?
    public var hello: SessionHello?
    public private(set) var mode: TouchMode = .touch
    /// Size of the view the picture is fitted into.
    public var viewSize = Pt(0, 0) { didSet { clampZoom() } }
    /// Guest screen size in pixels (hello, layout, decoded picture).
    public var guestSize = Pt(0, 0)
    /// Screen scale (pixels per point), for relative motion in the gaming profile.
    public var screenScale: Double = 1
    public private(set) var zoom: Double = 1
    public private(set) var tx: Double = 0, ty: Double = 0
    /// Trackpad mode: the client-drawn pointer, in guest pixels.
    public private(set) var cursor: Pt?
    /// Cursor position the node last reported (cursor channel), used to start the trackpad pointer there.
    public var reportedCursor: Pt?
    /// Recent gestures (diagnostics, CI proofs): "tap", "right-click", "scroll", "pinch-start", ...
    public private(set) var gestures: [String] = []
    /// Called whenever zoom, pan or the trackpad pointer moved (the view redraws).
    public var onViewChange: (() -> Void)?

    private struct Touch { var x0, y0, x, y: Double }
    private var pts: [Int: Touch] = [:]
    private var order: [Int] = []
    private enum Kind { case one, two, three }
    private struct Gesture {
        var kind: Kind
        var t0: Double
        var t1 = 0.0
        var moved = false
        var pressed = false
        var lx = 0.0, ly = 0.0
        var tapDrag = false
        var holdAt: Double?
        var p: (x: Int, y: Int)?
        var decided: String?
        var d0 = 1.0, m0x = 0.0, m0y = 0.0, lmx = 0.0, lmy = 0.0
        var z0 = 1.0, tx0 = 0.0, ty0 = 0.0, ax = 0.0, ay = 0.0
    }
    private var g: Gesture?
    private var lastTapEnd = -1e12

    public init(input: ConsoleInput) { self.input = input }

    public var active: Bool { settings != nil && hello != nil && hello?.viewOnly != true }

    func note(_ s: String) {
        gestures.append(s)
        if gestures.count > 200 { gestures.removeFirst(gestures.count - 200) }
    }

    public func setMode(_ m: TouchMode) {
        mode = m
        if m == .trackpad { cursorInit() }
        onViewChange?()
    }

    // MARK: geometry

    struct Fit { var s, ox, oy, gw, gh: Double }

    func fit() -> Fit? {
        let gw = guestSize.x, gh = guestSize.y
        guard gw > 0, gh > 0, viewSize.x > 0, viewSize.y > 0 else { return nil }
        let s = min(viewSize.x / gw, viewSize.y / gh)
        return Fit(s: s, ox: (viewSize.x - gw * s) / 2, oy: (viewSize.y - gh * s) / 2, gw: gw, gh: gh)
    }

    /// Guest pixel under a view point (zoom and pan included), clamped to the screen.
    public func guestPoint(_ q: Pt) -> (x: Int, y: Int)? {
        guard let f = fit() else { return nil }
        let px = (q.x - tx) / zoom, py = (q.y - ty) / zoom
        let x = Int(((px - f.ox) / f.s).rounded()), y = Int(((py - f.oy) / f.s).rounded())
        return (max(0, min(Int(f.gw) - 1, x)), max(0, min(Int(f.gh) - 1, y)))
    }

    /// View point of a guest pixel.
    public func viewPoint(gx: Double, gy: Double) -> Pt? {
        guard let f = fit() else { return nil }
        return Pt(tx + zoom * (f.ox + gx * f.s), ty + zoom * (f.oy + gy * f.s))
    }

    /// Size of one guest pixel on screen (cursor image scaling).
    public var guestPixelScale: Double { (fit()?.s ?? 1) * zoom }

    var maxZoom: Double { Double(settings?.maxZoomPct ?? 100) / 100 }

    func clampZoom() {
        let w = viewSize.x, h = viewSize.y
        zoom = max(1, min(zoom, maxZoom))
        tx = min(0, max(w - w * zoom, tx))
        ty = min(0, max(h - h * zoom, ty))
        if zoom == 1 { tx = 0; ty = 0 }
    }

    public func setZoom(_ z: Double, tx: Double = 0, ty: Double = 0) {
        zoom = z
        self.tx = tx
        self.ty = ty
        clampZoom()
        onViewChange?()
    }

    public func fitToScreen() {
        setZoom(1)
        note("fit")
    }

    // MARK: trackpad pointer

    func cursorInit() {
        guard cursor == nil, guestSize.x > 0, guestSize.y > 0 else { return }
        if let r = reportedCursor, r.x >= 0 { cursor = r } else { cursor = Pt((guestSize.x / 2).rounded(.down), (guestSize.y / 2).rounded(.down)) }
    }

    func followCursor() {
        guard zoom != 1, let c0 = cursor, let c = viewPoint(gx: c0.x, gy: c0.y) else { return }
        let w = viewSize.x, h = viewSize.y, m = min(w, h) * 0.1
        if c.x < m { tx += m - c.x } else if c.x > w - m { tx -= c.x - (w - m) }
        if c.y < m { ty += m - c.y } else if c.y > h - m { ty -= c.y - (h - m) }
        clampZoom()
    }

    func cursorBy(_ dx: Double, _ dy: Double) {
        guard let s = settings, let f = fit() else { return }
        let k = Double(s.trackpadSpeedPct) / 100
        if hello?.relativePointer == true {
            input.moveBy(dx: Int((dx * k * screenScale).rounded()), dy: Int((dy * k * screenScale).rounded()))
            return
        }
        cursorInit()
        guard var c = cursor else { return }
        c.x = max(0, min(f.gw - 1, c.x + dx * k / f.s))
        c.y = max(0, min(f.gh - 1, c.y + dy * k / f.s))
        cursor = c
        input.move(x: Int(c.x.rounded()), y: Int(c.y.rounded()))
        followCursor()
        onViewChange?()
    }

    var cursorPoint: (x: Int, y: Int)? {
        cursorInit()
        guard let c = cursor else { return nil }
        return (Int(c.x.rounded()), Int(c.y.rounded()))
    }

    // MARK: touches

    func midDist() -> (mx: Double, my: Double, d: Double)? {
        let ids = order.filter { pts[$0] != nil }
        guard ids.count >= 2, let a = pts[ids[0]], let b = pts[ids[1]] else { return nil }
        let d = ((a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y)).squareRoot()
        return ((a.x + b.x) / 2, (a.y + b.y) / 2, d == 0 ? 1 : d)
    }

    /// A finger touched the screen. Returns the time at which to call `holdTimer` (touch mode), if any.
    @discardableResult
    public func touchBegan(id: Int, at q: Pt, time now: Double) -> Double? {
        guard active, let s = settings else { return nil }
        pts[id] = Touch(x0: q.x, y0: q.y, x: q.x, y: q.y)
        order.append(id)
        if pts.count == 1 {
            var ng = Gesture(kind: .one, t0: now)
            ng.lx = q.x
            ng.ly = q.y
            ng.tapDrag = mode == .trackpad && now - lastTapEnd < Double(s.doubleTapMs)
            if mode == .touch {
                if let p = guestPoint(q) {
                    input.mark()
                    input.move(x: p.x, y: p.y)
                    ng.p = p
                }
                ng.holdAt = now + Double(s.tapMaxMs)
            }
            g = ng
            return ng.holdAt
        } else if pts.count == 2, let cur = g, cur.kind == .one, !cur.pressed, let md = midDist() {
            var ng = Gesture(kind: .two, t0: cur.t0)
            ng.t1 = now
            ng.d0 = md.d
            ng.m0x = md.mx
            ng.m0y = md.my
            ng.lmx = md.mx
            ng.lmy = md.my
            ng.z0 = zoom
            ng.tx0 = tx
            ng.ty0 = ty
            g = ng
        } else if pts.count == 3, g?.kind == .two, g?.decided == nil {
            g?.kind = .three
        }
        return nil
    }

    /// The hold deadline passed: a touch held still presses the button (touch mode drag, e.g. a window).
    public func holdTimer(time now: Double) {
        guard var cur = g, cur.kind == .one, let at = cur.holdAt, now >= at, !cur.moved, !cur.pressed else { return }
        cur.pressed = true
        cur.holdAt = nil
        g = cur
        input.button(.left, down: true)
        note("hold")
    }

    public func touchMoved(id: Int, at q: Pt, time now: Double) {
        touchesMoved([(id, q)], time: now)
    }

    /// Fingers moved: UIKit reports every finger that moved in one event; they are applied together, so a two-finger
    /// drag is not mistaken for a pinch by looking at one finger before the other.
    public func touchesMoved(_ moves: [(id: Int, at: Pt)], time now: Double) {
        var last: (Int, Pt)?
        for (id, q) in moves {
            guard var pt = pts[id] else { continue }
            pt.x = q.x
            pt.y = q.y
            pts[id] = pt
            last = (id, q)
        }
        guard let l = last else { return }
        gestureMoved(id: l.0, at: l.1, time: now)
    }

    private func gestureMoved(id: Int, at q: Pt, time now: Double) {
        guard let s = settings, let pt = pts[id], var cur = g else { return }
        let slop = Double(s.tapSlopPx)
        switch cur.kind {
        case .one:
            var fromX = cur.lx, fromY = cur.ly
            let dist = ((pt.x - pt.x0) * (pt.x - pt.x0) + (pt.y - pt.y0) * (pt.y - pt.y0)).squareRoot()
            if !cur.moved, dist > slop {
                // past the tap threshold: the travel so far counts too
                cur.moved = true
                cur.holdAt = nil
                fromX = pt.x0
                fromY = pt.y0
            }
            if mode == .touch {
                let p = guestPoint(q)
                if cur.moved, !cur.pressed {
                    cur.pressed = true
                    input.button(.left, down: true)
                    note("drag-start")
                }
                if let p { input.move(x: p.x, y: p.y) }
                cur.lx = q.x
                cur.ly = q.y
                g = cur
            } else {
                if cur.moved {
                    if cur.tapDrag, !cur.pressed {
                        cur.pressed = true
                        input.button(.left, down: true)
                        note("drag-start")
                    }
                    cur.lx = q.x
                    cur.ly = q.y
                    g = cur
                    cursorBy(q.x - fromX, q.y - fromY)
                } else {
                    cur.lx = q.x
                    cur.ly = q.y
                    g = cur
                }
            }
        case .two:
            guard let md = midDist() else { g = cur; return }
            if cur.decided == nil {
                let travel = ((md.mx - cur.m0x) * (md.mx - cur.m0x) + (md.my - cur.m0y) * (md.my - cur.m0y)).squareRoot()
                if abs(md.d / cur.d0 - 1) > 0.15 { cur.decided = "pinch" } else if travel > slop { cur.decided = "scroll" }
                if let d = cur.decided { note(d + "-start") }
            }
            if cur.decided == "pinch" {
                // keep the content under the fingers' first midpoint under their midpoint
                let px = (cur.m0x - cur.tx0) / cur.z0, py = (cur.m0y - cur.ty0) / cur.z0
                zoom = max(1, min(maxZoom, cur.z0 * md.d / cur.d0))
                tx = md.mx - px * zoom
                ty = md.my - py * zoom
                clampZoom()
                onViewChange?()
            } else if cur.decided == "scroll" {
                cur.ax += md.mx - cur.lmx
                cur.ay += md.my - cur.lmy
                let step = Double(s.scrollStepPx)
                while abs(cur.ay) >= step {
                    let sg: Double = cur.ay > 0 ? 1 : -1
                    input.wheel(dx: 0, dy: -Int(sg))
                    cur.ay -= sg * step
                    note("scroll")
                }
                while abs(cur.ax) >= step {
                    let sg: Double = cur.ax > 0 ? 1 : -1
                    input.wheel(dx: -Int(sg), dy: 0)
                    cur.ax -= sg * step
                    note("scroll")
                }
            }
            cur.lmx = md.mx
            cur.lmy = md.my
            g = cur
        case .three:
            g = cur
        }
    }

    public func touchEnded(id: Int, at q: Pt, time now: Double, cancelled: Bool = false) {
        guard pts[id] != nil else { return }
        pts[id] = nil
        order.removeAll { $0 == id }
        guard let s = settings, let cur = g else { return }
        switch cur.kind {
        case .one:
            if !cancelled, !cur.moved, !cur.pressed, now - cur.t0 < Double(s.tapMaxMs) {
                if mode == .touch {
                    input.click(.left, at: cur.p ?? guestPoint(q))
                } else {
                    input.click(.left, at: cursorPoint)
                }
                note("tap")
                lastTapEnd = now
            }
            if cur.pressed {
                input.button(.left, down: false)
                note("drag-end")
            }
            g = nil
        case .two, .three:
            guard pts.isEmpty else { return }
            let quick = now - cur.t1 < Double(s.tapMaxMs) * 2
            if !cancelled, cur.decided == nil, quick {
                let b: MouseButton = cur.kind == .three ? .middle : .right
                var p = cursorPoint
                if mode == .touch, let gp = guestPoint(Pt(cur.m0x, cur.m0y)) { p = gp }
                input.click(b, at: p)
                note(b == .right ? "right-click" : "middle-click")
            }
            if let d = cur.decided { note(d + "-end") }
            g = nil
        }
    }

    /// All touches gone at once (the system took them: a call, Control Center).
    public func cancelAll(time now: Double) {
        for id in Array(pts.keys) { touchEnded(id: id, at: Pt(pts[id]!.x, pts[id]!.y), time: now, cancelled: true) }
    }
}
