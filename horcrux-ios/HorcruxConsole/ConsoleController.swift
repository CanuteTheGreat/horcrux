import AVFoundation
import GameController
import HorcruxConsoleKit
import Network
import SwiftUI
import UIKit
import CryptoKit

/// Which transport a console session uses. The production one is the shared Rust client core (`CoreTransport`, module
/// `HorcruxClientCore` from ci/ios/build-core.sh); the UI tests' gesture checks use the synthetic node.
enum TransportFactory {
    static func make(selfTestHello: String) -> ConsoleTransport? {
        if QA.transport == "synthetic" { return SyntheticNode(helloJSON: selfTestHello) }
        #if canImport(HorcruxClientCore)
        return CoreTransport()
        #else
        return nil
        #endif
    }

    /// The hello the synthetic node sends. Its `mobile` block comes from the QA run (environment HXC_QA_HELLO: the UI
    /// tests pass the Kit's fixture, which ci/ios/check-ios.py keeps equal to the node's defaults); the app ships no
    /// copy of the node's settings.
    static var selfTestHello: String {
        if let h = ProcessInfo.processInfo.environment["HXC_QA_HELLO"], !h.isEmpty { return h }
        return #"{"t":"hello","profile":"desktop","input":true}"#
    }
}

func nowMs() -> Double { CACurrentMediaTime() * 1000 }

@MainActor
final class StatsBox: ObservableObject {
    @Published var json = "{}"
}

/// The invisible stats element the UI tests read; the only view that observes `StatsBox`.
struct StatsText: View {
    @ObservedObject var box: StatsBox
    var body: some View {
        Text(" ").font(.system(size: 1)).opacity(0.02)
            .accessibilityLabel(box.json)
            .accessibilityIdentifier("hxc-stats")
    }
}

/// Run on the main actor: at once when already on the main thread (the synthetic node delivers there, no extra hop
/// for a picture), else queued to it (a transport delivering on its own threads).
func onMain(_ body: @escaping @MainActor () -> Void) {
    if Thread.isMainThread { MainActor.assumeIsolated(body) } else { DispatchQueue.main.async { MainActor.assumeIsolated(body) } }
}

/// One console session: transport + session state + decoder + display + audio + network path + gamepads.
@MainActor
final class ConsoleController: NSObject, ObservableObject, ConsoleTransportDelegate {
    @Published var state: ConsoleTransportState = .connecting
    @Published var statusText = "Connecting..."
    @Published var keyboardOn = false
    @Published var padOn: Bool?
    @Published var physicalPads = 0
    @Published var zoomed = false
    @Published private(set) var viewOnly = false
    @Published private(set) var clipboardAvailable = false
    @Published private(set) var filesAvailable = false
    #if canImport(HorcruxClientCore)
    let files = GuestFiles()
    #endif
    private var clipboardDigest: String?
    private var lastViewport: Pt?
    private var pendingResize: Task<Void, Never>?
    /// Machine-readable session state for the UI tests, in its own object: it changes four times a second, and if it
    /// were published here the whole console screen (toolbar and its open menu included) would re-render with it, so
    /// the app never became idle for XCUITest and an open menu kept animating.
    let stats = StatsBox()

    let available: Bool
    let transport: ConsoleTransport?
    let session: ConsoleSession
    let decoder = H264Decoder()
    let displayLayer = AVSampleBufferDisplayLayer()
    private var thumb: [UInt8] = []
    private var tickTimer: Timer?
    private let pathMonitor = NWPathMonitor()
    private var audio: AudioOutput?
    private var gamepads: GamepadBridge?
    weak var screen: ScreenView?
    var taps = 0

    init(target: ConsoleTarget?) {
        let t = TransportFactory.make(selfTestHello: TransportFactory.selfTestHello)
        transport = t
        available = t != nil
        let sink: ConsoleChannelSink = t ?? LoopbackTransport()
        session = ConsoleSession(sink: sink, clock: nowMs)
        super.init()
        displayLayer.videoGravity = .resizeAspect
        displayLayer.backgroundColor = UIColor.black.cgColor
        session.userTouchMode = UserDefaults.standard.string(forKey: "touchMode").flatMap(TouchMode.init(rawValue:))
        if UserDefaults.standard.object(forKey: "dataSaver") != nil {
            session.userDataSaver = UserDefaults.standard.bool(forKey: "dataSaver")
        }
        session.touch.onViewChange = { [weak self] in
            guard let self else { return }
            self.zoomed = self.session.touch.zoom > 1
            self.screen?.applyZoom()
        }
        decoder.onFrame = { [weak self] pb, pts in self?.show(pb, pts) }
        guard let t, let target else { return }
        viewOnly = target.viewOnly
        #if canImport(HorcruxClientCore)
        files.core = t as? CoreTransport
        #endif
        t.delegate = self
        pathMonitor.pathUpdateHandler = { [weak self] p in
            let np = NetworkPath(isExpensive: p.isExpensive, isConstrained: p.isConstrained)
            Task { @MainActor in self?.session.setPath(np) }
        }
        pathMonitor.start(queue: .main)
        gamepads = GamepadBridge(input: session.input) { [weak self] n in self?.physicalPads = n }
        if let fixture = ProcessInfo.processInfo.environment["HXC_QA_CLIPBOARD"], QA.node != nil {
            UIPasteboard.general.string = fixture
        }
        t.connect(target)
        tickTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tick() }
        }
    }

    func stop() {
        pendingResize?.cancel()
        #if canImport(HorcruxClientCore)
        files.disconnect()
        #endif
        session.bye()
        transport?.close()
        tickTimer?.invalidate()
        pathMonitor.cancel()
        decoder.invalidate()
        audio?.stop()
        gamepads = nil
    }

    private func tick() {
        session.tick()
        let s = session
        var o: [String: Any] = [
            "state": "\(state)", "frames": s.framesDecoded, "decode_errors": decoder.decodeErrors,
            "decode_ms": decoder.lastDecodeMs, "width": decoder.width, "height": decoder.height,
            "keys": s.input.sentKeys, "buttons": s.input.sentButtons, "motions": s.input.sentMotions,
            "wheel": s.input.sentWheel, "pads": s.input.sentPads, "gestures": s.touch.gestures,
            "mode": s.touch.mode.rawValue, "zoom": s.touch.zoom, "saver": s.saver.on, "saver_why": s.saver.why,
            "keyboard": keyboardOn, "input_to_frame_ms": s.inputToFrameMs, "rtt_ms": s.rttMs ?? -1,
            "has_settings": s.settings != nil,
        ]
        if let clipboardDigest { o["clipboard_sha256"] = clipboardDigest }
        if let n = transport as? SyntheticNode, let d = try? JSONEncoder().encode(n.stats()),
           let ns = try? JSONSerialization.jsonObject(with: d) { o["node"] = ns }
        #if canImport(HorcruxClientCore)
        if let c = transport as? CoreTransport {
            o["transport"] = "core"
            o["session_id"] = c.sessionID ?? ""
            o["path"] = c.path ?? ""
            o["audio_errors"] = c.opus?.errors ?? -1
        }
        #endif
        if let d = try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys]) {
            let j = String(decoding: d, as: UTF8.self)
            if stats.json != j { stats.json = j }
        }
    }

    // MARK: picture

    private func show(_ pb: CVPixelBuffer, _ pts: CMTime) {
        let changed = frameChanged(pb)
        session.frameDecoded(changed: changed)
        if decoder.width > 0 && (session.guest.x != Double(decoder.width) || session.guest.y != Double(decoder.height)) {
            session.setGuest(decoder.width, decoder.height)
        }
        guard let sample = H264Decoder.displaySample(pb, pts: pts) else { return }
        let r = displayLayer.sampleBufferRenderer
        if r.status == .failed { r.flush() }
        r.enqueue(sample)
    }

    /// The web client's change detector, on a 96x54 grid of luma samples (a pointer-sized change stays visible): a
    /// couple of samples moved by more than 64 (re-encoding noise moves many samples a little and does not count).
    private func frameChanged(_ pb: CVPixelBuffer) -> Bool {
        CVPixelBufferLockBaseAddress(pb, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
        guard CVPixelBufferGetPlaneCount(pb) > 0, let base = CVPixelBufferGetBaseAddressOfPlane(pb, 0) else { return true }
        let y = base.assumingMemoryBound(to: UInt8.self)
        let w = CVPixelBufferGetWidthOfPlane(pb, 0), h = CVPixelBufferGetHeightOfPlane(pb, 0)
        let rs = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
        var t = [UInt8]()
        t.reserveCapacity(96 * 54)
        for gy in 0 ..< 54 {
            for gx in 0 ..< 96 { t.append(y[(gy * h / 54 + h / 108) * rs + gx * w / 96 + w / 192]) }
        }
        defer { thumb = t }
        guard thumb.count == t.count else { return true }
        var n = 0
        for i in 0 ..< t.count where abs(Int(t[i]) - Int(thumb[i])) > 64 {
            n += 1
            if n >= 2 { return true }
        }
        return false
    }

    // MARK: transport delegate

    nonisolated func transport(didReceiveVideo annexB: Data, time: Double) {
        onMain { [self] in
            decoder.decode(annexB: annexB, pts: CMTime(seconds: time, preferredTimescale: 90000))
        }
    }

    nonisolated func transport(didReceiveAudio pcm: [Float], sampleRate: Double, channels: Int) {
        onMain { [self] in
            if audio == nil { audio = AudioOutput() }
            audio?.play(pcm, sampleRate: sampleRate, channels: channels)
        }
    }

    nonisolated func transport(didReceive text: String, on channel: ConsoleChannel) {
        onMain { [self] in
            if channel == .clip, clipboardAvailable,
               let object = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
               let clipboard = object["text"] as? String {
                UIPasteboard.general.string = clipboard
                if ProcessInfo.processInfo.environment["HXC_QA_CLIPBOARD"] != nil, QA.node != nil,
                   let actual = UIPasteboard.general.string {
                    clipboardDigest = SHA256.hash(data: Data(actual.utf8)).map { String(format: "%02x", $0) }.joined()
                }
                return
            }
            #if canImport(HorcruxClientCore)
            if channel == .files { files.receive(text); return }
            #endif
            guard channel == .ctl, let m = session.handleCtl(text) else { return }
            switch m {
            case let .hello(h):
                viewOnly = h.viewOnly
                clipboardAvailable = h.clipboard == true
                filesAvailable = h.files == true
                lastViewport = nil
                statusText = (h.recording == true ? "● REC (this session is recorded) - " : "")
                    + "Connected: \(h.codec ?? "?") \(h.profile ?? "")" + (h.viewOnly ? " (view only)" : "")
                    + (h.mobile == nil ? " (this node sends no touch settings: update it for touch input)" : "")
                screen?.helloArrived()
            case let .error(e):
                statusText = e
            case let .reconnecting(why):
                // the guest's node failed or the guest moved: the session
                // comes back by itself on its new node
                statusText = "Reconnecting (\(why))..."
            case let .resumed(node):
                statusText = node.map { "Reconnected on \($0), starting the picture..." } ?? "Reconnected, starting the picture..."
            case .denied:
                statusText = session.denied.last ?? statusText
            default:
                break
            }
        }
    }

    nonisolated func transport(didReceive _: Data, on _: ConsoleChannel) {}

    nonisolated func transport(stateChanged s: ConsoleTransportState) {
        onMain { [self] in
            state = s
            switch s {
            case .connecting: statusText = "Connecting..."
            case .connected: if session.hello == nil { statusText = "Starting the picture..." }
            case .reconnecting: statusText = "Connection interrupted, reconnecting..."
            case let .failed(e): statusText = "Not connected: \(e)"
            case .closed: statusText = "Closed"
            }
        }
    }

    func viewportChanged(width: Double, height: Double) {
        guard session.hello?.resize == true, !viewOnly, !keyboardOn, width >= 64, height >= 64 else { return }
        let viewport = Pt(width, height)
        pendingResize?.cancel()
        pendingResize = Task { [weak self] in
            do { try await Task.sleep(for: .milliseconds(400)) } catch { return }
            guard let self, !keyboardOn, viewport != lastViewport else { return }
            lastViewport = viewport
            session.requestResize(widthPx: width, heightPx: height)
        }
    }

    func sendClipboard() {
        guard clipboardAvailable, !viewOnly, let text = UIPasteboard.general.string else { return }
        session.input.clipboard(text)
    }

    // MARK: user switches

    func toggleMode() {
        let m: TouchMode = session.touch.mode == .touch ? .trackpad : .touch
        session.setUserTouchMode(m)
        UserDefaults.standard.set(m.rawValue, forKey: "touchMode")
        objectWillChange.send()
    }

    func toggleSaver() {
        let on = !session.saver.on
        session.setUserDataSaver(on)
        UserDefaults.standard.set(on, forKey: "dataSaver")
        objectWillChange.send()
    }

    var padVisible: Bool {
        if viewOnly { return false }
        guard let s = session.settings else { return padOn ?? false }
        return virtualGamepadVisible(setting: s.virtualGamepad, userChoice: padOn, hello: session.hello, physicalPads: physicalPads)
    }

    var keyBarWanted: Bool { session.settings?.keyBar ?? false }
}

/// Decoded audio out (the transport decodes Opus; PCM arrives here). Starts on the first samples.
final class AudioOutput {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private var format: AVAudioFormat?

    func play(_ pcm: [Float], sampleRate: Double, channels: Int) {
        guard channels > 0, !pcm.isEmpty else { return }
        if format?.sampleRate != sampleRate || format?.channelCount != AVAudioChannelCount(channels) {
            engine.stop()
            guard let f = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: AVAudioChannelCount(channels)) else { return }
            format = f
            try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try? AVAudioSession.sharedInstance().setActive(true)
            engine.attach(player)
            engine.connect(player, to: engine.mainMixerNode, format: f)
            try? engine.start()
            player.play()
        }
        guard let f = format, let buf = AVAudioPCMBuffer(pcmFormat: f, frameCapacity: AVAudioFrameCount(pcm.count / channels)) else { return }
        buf.frameLength = buf.frameCapacity
        for c in 0 ..< channels {
            let dst = buf.floatChannelData![c]
            for i in 0 ..< Int(buf.frameLength) { dst[i] = pcm[i * channels + c] }
        }
        player.scheduleBuffer(buf)
    }

    func stop() {
        player.stop()
        engine.stop()
    }
}

/// Physical gamepads (MFi, Xbox, PlayStation, Switch Pro) through GameController.framework, mapped to the W3C
/// standard layout the node expects.
final class GamepadBridge {
    let input: ConsoleInput
    let onCount: (Int) -> Void
    private var observers: [NSObjectProtocol] = []
    private var states: [ObjectIdentifier: PadState] = [:]

    init(input: ConsoleInput, onCount: @escaping (Int) -> Void) {
        self.input = input
        self.onCount = onCount
        GCController.shouldMonitorBackgroundEvents = false
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] _ in self?.rescan() })
        observers.append(nc.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] _ in self?.rescan() })
        rescan()
    }

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    func rescan() {
        let pads = GCController.controllers().filter { $0.extendedGamepad != nil }
        onCount(pads.count)
        states = states.filter { k, _ in pads.contains { ObjectIdentifier($0) == k } }
        for (i, c) in pads.enumerated() {
            let id = ObjectIdentifier(c)
            if states[id] == nil { states[id] = PadState(index: i & 3) }
            c.extendedGamepad?.valueChangedHandler = { [weak self] g, _ in self?.changed(id, g) }
        }
    }

    private func changed(_ id: ObjectIdentifier, _ g: GCExtendedGamepad) {
        guard var s = states[id] else { return }
        let b: [(Int, GCControllerButtonInput?)] = [
            (0, g.buttonA), (1, g.buttonB), (2, g.buttonX), (3, g.buttonY), (4, g.leftShoulder), (5, g.rightShoulder),
            (6, g.leftTrigger), (7, g.rightTrigger), (8, g.buttonOptions), (9, g.buttonMenu),
            (10, g.leftThumbstickButton), (11, g.rightThumbstickButton), (12, g.dpad.up), (13, g.dpad.down),
            (14, g.dpad.left), (15, g.dpad.right), (16, g.buttonHome),
        ]
        for (i, btn) in b { s.set(button: i, pressed: btn?.isPressed ?? false, value: Double(btn?.value ?? 0)) }
        // GameController's y axis points up, the standard mapping's down
        s.axes = [Double(g.leftThumbstick.xAxis.value), Double(-g.leftThumbstick.yAxis.value),
                  Double(g.rightThumbstick.xAxis.value), Double(-g.rightThumbstick.yAxis.value)]
        guard s != states[id] else { return }
        states[id] = s
        input.pad(s)
    }
}
