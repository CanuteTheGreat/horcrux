#if canImport(HorcruxClientCore)
import AVFoundation
import Foundation
import HorcruxClientCore
import HorcruxConsoleKit

/// The production transport: the shared Rust client core (crates/horcrux-console-ffi, the same session, signalling
/// and WebRTC code as the desktop app and the Android app), linked as the `HorcruxClientCore` module that
/// ci/ios/build-core.sh generates (uniffi Swift bindings + the static library for device and simulator).
///
/// The app's channel payloads (HorcruxConsoleKit's wire format, identical to the web client's) are handed to the core
/// call that sends the same bytes; the core hands back H.264 access units, Opus packets and channel messages.
final class CoreTransport: ConsoleTransport, @unchecked Sendable {
    weak var delegate: ConsoleTransportDelegate?
    private let queue = DispatchQueue(label: "horcrux.console.core")
    private let lock = NSLock()
    private var session: HorcruxClientCore.Session?
    private var listener: Listener?
    private var closed = false
    /// Messages produced before the session exists (the app's first ctl/ping): sent once it is open.
    private var early: [(ConsoleChannel, ConsolePayload)] = []
    /// File commands issued before the session exists (the print folder at session start): run once it is open.
    private var earlyFiles: [(HorcruxClientCore.Session) -> Void] = []
    private lazy var files = CoreFiles(owner: self)
    var filesBackend: FilesBackend? { files }
    /// The node's id for this session (GET /api/console/<vm>/hxc/sessions), for diagnostics and the CI proofs.
    private(set) var sessionID: String?
    private(set) var path: String?
    let opus = OpusDecoder()

    func connect(_ target: ConsoleTarget) {
        delegate?.transport(stateChanged: .connecting)
        queue.async { [weak self] in self?.open(target) }
    }

    private func open(_ target: ConsoleTarget) {
        let config = NodeConfig(node: target.node.absoluteString, user: target.user,
                                certSha256: target.pinnedSHA256 ?? "", caPem: Data(), connectTimeoutMs: 20000)
        let l = Listener(owner: self)
        do {
            let node = try HorcruxClientCore.Node.withToken(config: config, token: target.token)
            let s = try node.open(vm: target.vm, profile: target.profile ?? "", audio: true, listener: l)
            lock.lock()
            if closed {
                lock.unlock()
                s.end()
                return
            }
            session = s
            listener = l
            sessionID = s.id()
            path = s.path()
            let pending = early
            early = []
            let pendingFiles = earlyFiles
            earlyFiles = []
            lock.unlock()
            for (c, p) in pending { deliver(s, c, p) }
            for op in pendingFiles { op(s) }
        } catch {
            delegate?.transport(stateChanged: .failed("\(error)"))
        }
    }

    func close() {
        lock.lock()
        closed = true
        let s = session
        session = nil
        early = []
        earlyFiles = []
        lock.unlock()
        s?.end()
        delegate?.transport(stateChanged: .closed)
    }

    func send(_ channel: ConsoleChannel, _ payload: ConsolePayload) {
        lock.lock()
        guard let s = session else {
            if !closed, early.count < 256 { early.append((channel, payload)) }
            lock.unlock()
            return
        }
        lock.unlock()
        deliver(s, channel, payload)
    }

    /// Runs a file command on the session, or when it opens.
    fileprivate func withSession(_ op: @escaping (HorcruxClientCore.Session) -> Void) {
        lock.lock()
        guard let s = session else {
            if !closed, earlyFiles.count < 64 { earlyFiles.append(op) }
            lock.unlock()
            return
        }
        lock.unlock()
        op(s)
    }

    private func deliver(_ s: HorcruxClientCore.Session, _ channel: ConsoleChannel, _ payload: ConsolePayload) {
        switch (channel, payload) {
        case let (.ctl, .text(t)):
            try? s.ctl(json: t)
        case let (.keys, .text(t)):
            guard let o = (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any],
                  let kind = o["t"] as? String else { return }
            let int = { (k: String) in Int32((o[k] as? NSNumber)?.intValue ?? 0) }
            switch kind {
            case "down", "up":
                if let code = o["code"] as? String { s.key(code: code, down: kind == "down") }
            case "btn":
                s.button(button: int("b"), down: (o["down"] as? Bool) ?? false)
            case "wheel":
                s.wheel(dx: int("dx"), dy: int("dy"))
            default:
                break
            }
        case let (.input, .binary(d)):
            guard d.count == 13 else { return }
            let x = Self.i32(d, 5), y = Self.i32(d, 9)
            if d[d.startIndex] == 2 { s.motionRel(dx: x, dy: y) } else { s.motionAbs(x: x, y: y) }
        case let (.pad, .binary(d)):
            guard d.count == 16 else { return }
            let b = [UInt8](d)
            let u32 = UInt32(b[1]) | UInt32(b[2]) << 8 | UInt32(b[3]) << 16 | UInt32(b[4]) << 24
            let i16 = { (o: Int) in Int16(bitPattern: UInt16(b[o]) | UInt16(b[o + 1]) << 8) }
            s.pad(state: HorcruxClientCore.PadState(index: Int32(b[0]), buttons: Int32(bitPattern: u32), lx: i16(5), ly: i16(7),
                                                     rx: i16(9), ry: i16(11), lt: Int32(b[13]), rt: Int32(b[14])))
        case let (.clip, .text(t)):
            if let o = (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any], let text = o["text"] as? String {
                s.clipboard(text: text)
            }
        default:
            break
        }
    }

    static func i32(_ d: Data, _ at: Int) -> Int32 {
        let b = [UInt8](d)
        return Int32(bitPattern: UInt32(b[at]) | UInt32(b[at + 1]) << 8 | UInt32(b[at + 2]) << 16 | UInt32(b[at + 3]) << 24)
    }

    /// Core events arrive on a library thread; the controller hops to the main actor itself.
    final class Listener: HorcruxClientCore.ConsoleListener, @unchecked Sendable {
        weak var owner: CoreTransport?
        init(owner: CoreTransport) { self.owner = owner }

        func onConnected() { owner?.delegate?.transport(stateChanged: .connected) }

        func onVideo(accessUnit: Data) {
            owner?.delegate?.transport(didReceiveVideo: accessUnit, time: CACurrentMediaTime())
        }

        func onAudio(packet: Data) {
            guard let o = owner, let pcm = o.opus?.decode(packet) else { return }
            o.delegate?.transport(didReceiveAudio: pcm, sampleRate: 48000, channels: 2)
        }

        func onFiles(json: String) { owner?.delegate?.transport(didReceiveFiles: json) }
        func onCtl(json: String) { owner?.delegate?.transport(didReceive: json, on: .ctl) }
        func onCursor(json: String) { owner?.delegate?.transport(didReceive: json, on: .cursor) }

        func onClip(text: String) {
            let d = (try? JSONSerialization.data(withJSONObject: ["t": "text", "text": text])) ?? Data()
            owner?.delegate?.transport(didReceive: String(decoding: d, as: UTF8.self), on: .clip)
        }

        func onClosed(reason: String) {
            guard let o = owner else { return }
            o.lock.lock()
            let wanted = o.closed
            o.session = nil
            o.lock.unlock()
            if !wanted { o.delegate?.transport(stateChanged: .failed(reason)) }
        }
    }
}

/// The core's file transfer and printer commands (uniffi `files_*`; ids are below 2^31).
final class CoreFiles: FilesBackend {
    private weak var owner: CoreTransport?
    init(owner: CoreTransport) { self.owner = owner }

    func filesList(req: Int, path: String) { owner?.withSession { $0.filesList(req: UInt32(req), path: path) } }
    func filesUpload(id: Int, localPath: String, guestDir: String) {
        owner?.withSession { $0.filesUpload(id: UInt32(id), localPath: localPath, guestDir: guestDir) }
    }

    func filesDownload(id: Int, guestPath: String, localDir: String) {
        owner?.withSession { $0.filesDownload(id: UInt32(id), guestPath: guestPath, localDir: localDir) }
    }

    func filesCancel(id: Int) { owner?.withSession { $0.filesCancel(id: UInt32(id)) } }
    func filesPrintDir(_ dir: String) { owner?.withSession { $0.filesPrintDir(dir: dir) } }
}

/// Opus (the node's 48 kHz stereo audio) to Float32 PCM with Apple's own decoder (AudioToolbox has Opus since iOS 11),
/// so the app carries no codec library. A packet that does not decode is counted and dropped.
final class OpusDecoder: @unchecked Sendable {
    private let input: AVAudioFormat
    private let output: AVAudioFormat
    private let converter: AVAudioConverter
    private let lock = NSLock()
    private(set) var errors = 0

    init?() {
        var asbd = AudioStreamBasicDescription(mSampleRate: 48000, mFormatID: kAudioFormatOpus, mFormatFlags: 0,
                                               mBytesPerPacket: 0, mFramesPerPacket: 960, mBytesPerFrame: 0,
                                               mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        guard let i = AVAudioFormat(streamDescription: &asbd),
              let o = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 2, interleaved: false),
              let c = AVAudioConverter(from: i, to: o)
        else { return nil }
        input = i
        output = o
        converter = c
    }

    func decode(_ packet: Data) -> [Float]? {
        lock.lock()
        defer { lock.unlock() }
        guard !packet.isEmpty else { return nil }
        let cb = AVAudioCompressedBuffer(format: input, packetCapacity: 1, maximumPacketSize: packet.count)
        packet.withUnsafeBytes { cb.data.copyMemory(from: $0.baseAddress!, byteCount: packet.count) }
        cb.byteLength = UInt32(packet.count)
        cb.packetCount = 1
        cb.packetDescriptions?[0] = AudioStreamPacketDescription(mStartOffset: 0, mVariableFramesInPacket: 0,
                                                                 mDataByteSize: UInt32(packet.count))
        guard let out = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: 5760) else { return nil }
        var fed = false
        var err: NSError?
        let st = converter.convert(to: out, error: &err) { _, status in
            if fed {
                status.pointee = .noDataNow
                return nil
            }
            fed = true
            status.pointee = .haveData
            return cb
        }
        guard st != .error, out.frameLength > 0, let ch = out.floatChannelData else {
            errors += 1
            return nil
        }
        let n = Int(out.frameLength)
        var pcm = [Float](repeating: 0, count: n * 2)
        for i in 0 ..< n {
            pcm[i * 2] = ch[0][i]
            pcm[i * 2 + 1] = ch[1][i]
        }
        return pcm
    }
}
#endif
