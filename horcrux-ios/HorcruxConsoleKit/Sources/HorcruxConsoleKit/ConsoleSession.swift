import Foundation

/// The console session's state machine, platform-neutral: ctl handling (hello, layout, pings), the input objects
/// (touch model, soft keyboard, data saver) and the counters the CI proofs read. The app's console view owns one,
/// feeds it transport events and decoded-frame notifications, and draws from it.
public final class ConsoleSession {
    public let input: ConsoleInput
    public let touch: TouchModel
    public let keyboard: SoftKeyboard
    public let saver: DataSaver
    public private(set) weak var sink: ConsoleChannelSink?

    public private(set) var hello: SessionHello?
    public private(set) var settings: MobileSettings?
    public private(set) var guest = Pt(0, 0)
    public private(set) var lastError: String?
    public private(set) var rttMs: Double?
    public private(set) var framesDecoded = 0
    public private(set) var denied: [String] = []
    /// Input-to-picture samples (ms): from the first input after a picture change to the next decoded frame that
    /// changed the picture (the view tells, like the web client's change detector).
    public private(set) var inputToFrameMs: [Double] = []

    /// User choices that outlive a session (the app persists them): touch mode and data saver switch.
    public var userTouchMode: TouchMode?
    public var userDataSaver: Bool?
    public var path: NetworkPath?

    private var pings: [Int: Double] = [:]
    private var pingId = 0
    private var lastPing = -1e12
    private var inputAt: Double?
    private let clock: () -> Double

    /// `clock` returns milliseconds on a monotonic clock.
    public init(sink: ConsoleChannelSink, clock: @escaping () -> Double) {
        self.sink = sink
        self.clock = clock
        input = ConsoleInput(sink: sink)
        touch = TouchModel(input: input)
        keyboard = SoftKeyboard(input: input)
        saver = DataSaver(sink: sink)
        input.onMark = { [weak self] in self?.markInput() }
    }

    func markInput() {
        let t = clock()
        if inputAt == nil || t - inputAt! > 2000 { inputAt = t }
    }

    public var connected: Bool { hello != nil && lastError == nil }

    /// A ctl message from the node. Returns the parsed message (the view may react, e.g. show an error).
    @discardableResult
    public func handleCtl(_ text: String) -> CtlMessage? {
        guard let m = CtlMessage.parse(text) else { return nil }
        switch m {
        case let .hello(h):
            hello = h
            settings = h.mobile
            touch.hello = h
            touch.settings = h.mobile
            if let w = h.width, let hh = h.height, w > 0, hh > 0 { setGuest(w, hh) }
            touch.setMode(userTouchMode ?? h.mobile?.touchMode ?? .touch)
            saver.reset()
            applySaver()
        case let .layout(w, h):
            setGuest(w, h)
        case let .source(_, w, h):
            if let w, let h, w > 0, h > 0 { setGuest(w, h) }
        case let .pong(id):
            if let sent = pings.removeValue(forKey: id) { rttMs = clock() - sent }
        case let .denied(what, privilege):
            denied.append("\(what ?? "input") needs \(privilege ?? "a privilege")")
        case let .error(msg):
            lastError = msg
        default:
            break
        }
        return m
    }

    public func setGuest(_ w: Int, _ h: Int) {
        guest = Pt(Double(w), Double(h))
        touch.guestSize = guest
    }

    public func applySaver() {
        saver.apply(settings: settings, user: userDataSaver, path: path)
    }

    public func setPath(_ p: NetworkPath) {
        path = p
        applySaver()
    }

    public func setUserDataSaver(_ on: Bool?) {
        userDataSaver = on
        applySaver()
    }

    public func setUserTouchMode(_ m: TouchMode) {
        userTouchMode = m
        touch.setMode(m)
    }

    /// Call about every frame or second: sends the 1 s ping.
    public func tick() {
        let now = clock()
        guard hello != nil, now - lastPing >= 1000 else { return }
        lastPing = now
        pingId += 1
        pings[pingId] = now
        if pings.count > 20 { pings.removeAll() }
        sink?.send(.ctl, .text(Ctl.ping(id: pingId)))
    }

    /// A picture was decoded. `changed` = it differs visibly from the previous one.
    public func frameDecoded(changed: Bool) {
        framesDecoded += 1
        guard changed, let at = inputAt else { return }
        let ms = clock() - at
        inputAt = nil
        inputToFrameMs.append(ms)
        if inputToFrameMs.count > 50 { inputToFrameMs.removeFirst() }
        sink?.send(.ctl, .text(Ctl.report(inputToFrameMs: ms, rttMs: rttMs)))
    }

    /// The guest screen should follow the view (guest tools can resize): pixel size, even numbers.
    public func requestResize(widthPx: Double, heightPx: Double) {
        guard hello?.resize == true, hello?.viewOnly == false,
              widthPx.isFinite, heightPx.isFinite,
              (64 ... Double(Int32.max)).contains(widthPx), (64 ... Double(Int32.max)).contains(heightPx) else { return }
        sink?.send(.ctl, .text(Ctl.resize(width: Int(widthPx) & ~1, height: Int(heightPx) & ~1)))
    }

    public func reportDisplay(refreshHz: Int) {
        guard refreshHz > 0 else { return }
        sink?.send(.ctl, .text(Ctl.display(refreshHz: refreshHz)))
    }

    public func bye() { sink?.send(.ctl, .text(Ctl.bye)) }
}
