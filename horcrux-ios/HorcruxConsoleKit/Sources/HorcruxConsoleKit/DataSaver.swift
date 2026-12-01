import Foundation

/// What the network path looks like (from `NWPathMonitor` in the app: `isExpensive` = cellular or a personal
/// hotspot, `isConstrained` = Low Data Mode).
public struct NetworkPath: Equatable, Sendable {
    public var isExpensive: Bool
    public var isConstrained: Bool
    public init(isExpensive: Bool, isConstrained: Bool) {
        self.isExpensive = isExpensive
        self.isConstrained = isConstrained
    }
}

/// The data saver: caps the stream's bitrate and frame rate (node values `mobile.data_saver_max_kbps/_fps`) on
/// cellular and in Low Data Mode, by the node setting `mobile.data_saver`, or by the user's own switch. Sends ctl
/// `limits` only when the decision changes, and never sends a "lift" for caps that were never set (client.html
/// `applySaver`). Unlike Safari, the app can see cellular and Low Data Mode, so `auto` works on iPhones too.
public final class DataSaver {
    public private(set) var on = false
    public private(set) var why = ""
    private var sent: (Int, Int)?
    public weak var sink: ConsoleChannelSink?

    public init(sink: ConsoleChannelSink? = nil) { self.sink = sink }

    public static func decide(setting: AutoSwitch, user: Bool?, path: NetworkPath?) -> (on: Bool, why: String) {
        if let user { return (user, "your choice") }
        switch setting {
        case .on: return (true, "node setting")
        case .off: return (false, "node setting")
        case .auto:
            guard let path else { return (false, "network unknown") }
            if path.isConstrained { return (true, "Low Data Mode") }
            if path.isExpensive { return (true, "mobile data") }
            return (false, "Wi-Fi or wired")
        }
    }

    /// Re-evaluate (settings arrived, the path changed, the user flipped the switch). Returns the ctl text it sent.
    @discardableResult
    public func apply(settings: MobileSettings?, user: Bool?, path: NetworkPath?) -> String? {
        guard let s = settings else { return nil }
        let d = Self.decide(setting: s.dataSaver, user: user, path: path)
        on = d.on
        why = d.why
        let want = on ? (s.dataSaverMaxKbps, s.dataSaverMaxFps) : (0, 0)
        if let sent, sent == want { return nil }
        if !on && sent == nil { return nil }
        guard let sink else { return nil }
        sent = want
        let msg = Ctl.limits(maxKbps: want.0, maxFps: want.1)
        sink.send(.ctl, .text(msg))
        return msg
    }

    /// A new session starts with no caps on the node side.
    public func reset() { sent = nil }
}
