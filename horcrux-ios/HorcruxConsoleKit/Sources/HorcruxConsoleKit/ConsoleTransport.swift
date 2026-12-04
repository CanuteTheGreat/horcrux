import Foundation

/// What the console view needs from a connection to a VM. The production implementation is the shared Rust client
/// core (crates/horcrux-console-ffi: the desktop app's session, signalling and WebRTC as a library with uniffi
/// bindings), wrapped by the app's `CoreTransport`. Tests use `LoopbackTransport` and `SyntheticNode`.
public protocol ConsoleTransportDelegate: AnyObject {
    /// One H.264 access unit in Annex-B form, with its RTP timestamp in seconds.
    func transport(didReceiveVideo annexB: Data, time: Double)
    /// Decoded audio: interleaved Float32 PCM.
    func transport(didReceiveAudio pcm: [Float], sampleRate: Double, channels: Int)
    /// A text message on a data channel (ctl, cursor, clip).
    func transport(didReceive text: String, on channel: ConsoleChannel)
    /// Binary data on a channel (console bytes).
    func transport(didReceive data: Data, on channel: ConsoleChannel)
    func transport(stateChanged state: ConsoleTransportState)
    /// A file transfer / guest printer event from the core (JSON, see `FileEvent`; C5).
    func transport(didReceiveFiles json: String)
}

public extension ConsoleTransportDelegate {
    func transport(didReceiveFiles _: String) {}
}

public enum ConsoleTransportState: Equatable, Sendable {
    case connecting
    case connected
    /// Lost the path; the transport re-signals by itself (ICE restart, failover to another node: C4).
    case reconnecting
    case failed(String)
    case closed
}

/// Connection parameters handed to the transport.
public struct ConsoleTarget: Equatable, Sendable {
    public var node: URL
    /// The signed-in user (the core binds the console ticket to it).
    public var user: String
    public var token: String
    public var vm: String
    public var profile: String?
    /// SHA-256 of the node certificate the user trusted (nil = system trust).
    public var pinnedSHA256: String?

    public init(node: URL, user: String = "", token: String, vm: String, profile: String? = nil, pinnedSHA256: String? = nil) {
        self.node = node
        self.user = user
        self.token = token
        self.vm = vm
        self.profile = profile
        self.pinnedSHA256 = pinnedSHA256
    }
}

public protocol ConsoleTransport: ConsoleChannelSink {
    var delegate: ConsoleTransportDelegate? { get set }
    func connect(_ target: ConsoleTarget)
    func close()
    /// File transfer and the guest printer (C5); nil when the transport has none.
    var filesBackend: FilesBackend? { get }
}

public extension ConsoleTransport {
    var filesBackend: FilesBackend? { nil }
}

/// A transport with no network, for tests and the app's self-test screen: it records everything the app sends and
/// lets the test push pictures and ctl messages in.
public final class LoopbackTransport: ConsoleTransport {
    public weak var delegate: ConsoleTransportDelegate?
    public private(set) var sent: [(ConsoleChannel, ConsolePayload)] = []
    public private(set) var target: ConsoleTarget?
    private let lock = NSLock()

    public init() {}

    public func connect(_ target: ConsoleTarget) {
        self.target = target
        delegate?.transport(stateChanged: .connecting)
    }

    public func close() { delegate?.transport(stateChanged: .closed) }

    public func send(_ channel: ConsoleChannel, _ payload: ConsolePayload) {
        lock.lock()
        sent.append((channel, payload))
        lock.unlock()
    }

    public func sentTexts(_ channel: ConsoleChannel) -> [String] {
        lock.lock()
        defer { lock.unlock() }
        return sent.compactMap { c, p in
            if c == channel, case let .text(t) = p { return t }
            return nil
        }
    }

    public func sentBinary(_ channel: ConsoleChannel) -> [Data] {
        lock.lock()
        defer { lock.unlock() }
        return sent.compactMap { c, p in
            if c == channel, case let .binary(d) = p { return d }
            return nil
        }
    }

    public func clear() {
        lock.lock()
        sent.removeAll()
        lock.unlock()
    }

    // feeding side
    public func pushCtl(_ text: String) { delegate?.transport(didReceive: text, on: .ctl) }
    public func pushVideo(_ annexB: Data, time: Double) { delegate?.transport(didReceiveVideo: annexB, time: time) }
    public func setState(_ s: ConsoleTransportState) { delegate?.transport(stateChanged: s) }
}
