import Foundation

/// The session's data channels (docs/design/horcrux-console.md section 4). The transport (the shared Rust client core,
/// phase C7 step 2) owns the WebRTC peer connection; the app only produces and consumes these payloads.
public enum ConsoleChannel: String, CaseIterable, Sendable {
    /// JSON control messages (hello, layout, stats, limits, resize, ping...), reliable + ordered.
    case ctl
    /// Keys, buttons and wheel steps (JSON), reliable + ordered.
    case keys
    /// Pointer motion (13-byte binary), unordered, no retransmits.
    case input
    /// Gamepad state (16-byte binary), unordered, no retransmits.
    case pad
    /// Clipboard text (JSON), reliable.
    case clip
    /// Cursor shape/position from the node (JSON), reliable.
    case cursor
    /// File transfer and print-job events from the node (JSON: listing, progress, done, failed, print), reliable.
    /// The app shows no transfer UI yet: the events are delivered and ignored.
    case files
    /// Serial text console bytes, reliable.
    case console
}

public enum ConsolePayload: Equatable, Sendable {
    case text(String)
    case binary(Data)
}

/// Where outgoing messages go (the transport; tests record them).
public protocol ConsoleChannelSink: AnyObject {
    func send(_ channel: ConsoleChannel, _ payload: ConsolePayload)
}

/// Mouse buttons as the web client numbers them (DOM `MouseEvent.button`).
public enum MouseButton: Int, Sendable {
    case left = 0, middle = 1, right = 2
}

func json(_ obj: [String: Any]) -> String {
    // sorted keys: deterministic bytes (tests compare them); the node ignores key order
    let d = (try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])) ?? Data("{}".utf8)
    return String(decoding: d, as: UTF8.self)
}

/// Encodes input the way the web client does (crates/horcrux-vm/src/console/hxc/client.html): motion is
/// `[kind u8][seq u32 LE][x i32 LE][y i32 LE]` with kind 1 = absolute guest pixel, 2 = relative; keys use DOM `code`
/// names; buttons/wheel are JSON on `keys`.
public final class ConsoleInput {
    public weak var sink: ConsoleChannelSink?
    private(set) public var seq: UInt32 = 0
    /// Called for every input that starts the input-to-picture clock (latency probe in the console view).
    public var onMark: (() -> Void)?
    /// Counters for diagnostics and the CI proofs.
    public private(set) var sentKeys = 0, sentButtons = 0, sentMotions = 0, sentWheel = 0, sentPads = 0

    public init(sink: ConsoleChannelSink? = nil) { self.sink = sink }

    public static func motionBytes(kind: UInt8, seq: UInt32, x: Int32, y: Int32) -> Data {
        var d = Data(count: 13)
        d[0] = kind
        withUnsafeBytes(of: seq.littleEndian) { d.replaceSubrange(1 ..< 5, with: $0) }
        withUnsafeBytes(of: x.littleEndian) { d.replaceSubrange(5 ..< 9, with: $0) }
        withUnsafeBytes(of: y.littleEndian) { d.replaceSubrange(9 ..< 13, with: $0) }
        return d
    }

    func motion(_ kind: UInt8, _ x: Int, _ y: Int) {
        let clamp = { (v: Int) in Int32(max(Int(Int32.min), min(Int(Int32.max), v))) }
        sink?.send(.input, .binary(Self.motionBytes(kind: kind, seq: seq, x: clamp(x), y: clamp(y))))
        seq &+= 1
        sentMotions += 1
    }

    public func mark() { onMark?() }

    /// Absolute pointer position in guest pixels.
    public func move(x: Int, y: Int) { motion(1, x, y) }
    /// Relative pointer motion (gaming profile with guest tools).
    public func moveBy(dx: Int, dy: Int) { mark(); motion(2, dx, dy) }

    public func button(_ b: MouseButton, down: Bool) {
        if down { mark() }
        sink?.send(.keys, .text(json(["t": "btn", "b": b.rawValue, "down": down])))
        sentButtons += 1
    }

    public func click(_ b: MouseButton, at p: (x: Int, y: Int)?) {
        if let p { mark(); move(x: p.x, y: p.y) }
        button(b, down: true)
        button(b, down: false)
    }

    /// One wheel step per call (dx/dy are -1, 0 or 1, DOM sign: positive dy scrolls down).
    public func wheel(dx: Int, dy: Int) {
        mark()
        sink?.send(.keys, .text(json(["t": "wheel", "dx": dx, "dy": dy])))
        sentWheel += 1
    }

    /// A key by DOM `code` (`KeyA`, `Enter`, `ControlLeft`...).
    public func key(_ code: String, down: Bool) {
        if down { mark() }
        sink?.send(.keys, .text(json(["t": down ? "down" : "up", "code": code])))
        sentKeys += 1
    }

    public func tapKey(_ code: String) {
        key(code, down: true)
        key(code, down: false)
    }

    public func ctrlAltDel() {
        for c in ["ControlLeft", "AltLeft", "Delete"] { key(c, down: true) }
        for c in ["Delete", "AltLeft", "ControlLeft"] { key(c, down: false) }
    }

    public func pad(_ state: PadState) {
        mark()
        sink?.send(.pad, .binary(state.bytes()))
        sentPads += 1
    }

    public func clipboard(_ text: String) {
        sink?.send(.clip, .text(json(["t": "text", "text": text])))
    }
}

/// Outgoing ctl messages.
public enum Ctl {
    /// The client's own caps (mobile data saver); zeros lift them.
    public static func limits(maxKbps: Int, maxFps: Int) -> String {
        json(["t": "limits", "max_kbps": maxKbps, "max_fps": maxFps])
    }

    public static func resize(width: Int, height: Int, refreshHz: Int = 0) -> String {
        json(["t": "resize", "width": width, "height": height, "refresh_hz": refreshHz])
    }

    public static func display(refreshHz: Int) -> String { json(["t": "display", "refresh_hz": refreshHz]) }
    public static func ping(id: Int) -> String { json(["t": "ping", "id": id]) }
    public static let bye = json(["t": "bye"])
    public static func report(inputToFrameMs: Double, rttMs: Double?) -> String {
        var o: [String: Any] = ["t": "report", "input_to_frame_ms": inputToFrameMs]
        o["rtt_ms"] = rttMs ?? NSNull()
        return json(o)
    }
}

/// Incoming ctl messages the app acts on (everything else is kept as `.other`).
public enum CtlMessage: Equatable {
    case hello(SessionHello)
    case layout(width: Int, height: Int)
    case source(video: String?, width: Int?, height: Int?)
    case pong(id: Int)
    case stats([String: String])
    case denied(what: String?, privilege: String?)
    case disabled
    case error(String)
    /// The session was lost (the guest's node failed, the guest moved);
    /// the core re-establishes it on the guest's node (cluster console).
    case reconnecting(String)
    /// Re-established, on this node.
    case resumed(node: String?)
    case other(String)

    public static func parse(_ text: String) -> CtlMessage? {
        let data = Data(text.utf8)
        guard let o = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any], let t = o["t"] as? String else {
            return nil
        }
        let int = { (k: String) -> Int? in (o[k] as? NSNumber)?.intValue }
        switch t {
        case "hello":
            guard let h = try? JSONDecoder().decode(SessionHello.self, from: data) else { return nil }
            return .hello(h)
        case "layout":
            guard let w = int("width"), let h = int("height") else { return nil }
            return .layout(width: w, height: h)
        case "source":
            return .source(video: o["video"] as? String, width: int("width"), height: int("height"))
        case "pong":
            guard let id = int("id") else { return nil }
            return .pong(id: id)
        case "stats":
            var s = [String: String]()
            for (k, v) in o where k != "t" { s[k] = "\(v)" }
            return .stats(s)
        case "denied":
            return .denied(what: o["what"] as? String, privilege: o["privilege"] as? String)
        case "disabled":
            return .disabled
        case "error":
            return .error(o["message"] as? String ?? "error")
        case "reconnecting":
            return .reconnecting(o["reason"] as? String ?? "connection lost")
        case "resumed":
            return .resumed(node: (o["node"] as? String).flatMap { $0.isEmpty ? nil : $0 })
        default:
            return .other(t)
        }
    }
}
