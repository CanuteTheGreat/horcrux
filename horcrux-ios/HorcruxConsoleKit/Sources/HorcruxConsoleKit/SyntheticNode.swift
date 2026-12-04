#if canImport(VideoToolbox)
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// A node in a box, for the app's self-test and its CI proofs: it answers like a Horcrux node on the data channels
/// (hello, pong), keeps the guest state the app's input produces (pointer, buttons, keys, wheel, gamepad, limits) and
/// streams a real H.264 picture of that state (encoded with VideoToolbox, a marker at the pointer, the background
/// brightness stepping with every key), so the app's whole input -> picture path runs without a network. The real
/// transport is the shared Rust client core; this one exists so the decode, display, touch, keyboard and gamepad
/// paths are proven on the Simulator.
public final class SyntheticNode: ConsoleTransport {
    public weak var delegate: ConsoleTransportDelegate?
    public let width: Int, height: Int
    private let helloJSON: String
    private let queue = DispatchQueue(label: "hxc.synthetic-node")
    private var timer: DispatchSourceTimer?
    private var session: VTCompressionSession?
    private var frameNo: Int64 = 0
    private var dirty = true
    private var lastFrameAt = 0.0
    private var forceKey = true

    // guest state (read on any thread through `stats()`)
    private let lock = NSLock()
    private var px = 0, py = 0
    private var buttons = Set<Int>()
    private var st = Stats()

    public struct Stats: Codable, Equatable {
        public var motions = 0, clicks = 0, rightClicks = 0, middleClicks = 0, keysDown = 0, wheel = 0, pads = 0
        public var padButtons: UInt32 = 0
        public var lastKey = ""
        public var typed = ""
        public var limits: [String] = []
        public var framesSent = 0
        public var pointer: [Int] = [0, 0]
        /// What the synthetic guest's file system saw (C5): uploaded guest paths, downloaded guest paths, cancels.
        public var filesUploaded: [String] = []
        public var filesDownloaded: [String] = []
        public var filesCancelled = 0
        public var printDir = ""
    }

    /// The guest's file system and printer (the app's Files sheet and print notice run against it).
    public let guestFiles = SyntheticGuestFiles()
    public var filesBackend: FilesBackend? { guestFiles }

    public init(width: Int = 960, height: Int = 540, helloJSON: String) {
        self.width = width
        self.height = height
        // like a real node, the hello states the size of the picture this node sends (the QA fixture's size is another
        // node's): the app maps touches to guest pixels with it
        if var o = (try? JSONSerialization.jsonObject(with: Data(helloJSON.utf8))) as? [String: Any] {
            o["width"] = width
            o["height"] = height
            o["files"] = true
            o["print"] = true
            if let d = try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys]) {
                self.helloJSON = String(decoding: d, as: UTF8.self)
            } else {
                self.helloJSON = helloJSON
            }
        } else {
            self.helloJSON = helloJSON
        }
        px = width / 2
        py = height / 2
        guestFiles.emit = { [weak self] json in
            DispatchQueue.main.async { self?.delegate?.transport(didReceiveFiles: json) }
        }
    }

    public func stats() -> Stats {
        lock.lock()
        defer { lock.unlock() }
        var s = st
        s.pointer = [px, py]
        s.filesUploaded = guestFiles.uploads
        s.filesDownloaded = guestFiles.downloads
        s.filesCancelled = guestFiles.cancels
        s.printDir = guestFiles.printDirectory ?? ""
        return s
    }

    public func connect(_: ConsoleTarget) {
        delegate?.transport(stateChanged: .connecting)
        queue.async { [weak self] in self?.start() }
    }

    public func close() {
        queue.sync {
            timer?.cancel()
            timer = nil
            if let s = session { VTCompressionSessionInvalidate(s) }
            session = nil
        }
        delegate?.transport(stateChanged: .closed)
    }

    private func start() {
        var s: VTCompressionSession?
        VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height),
                                   codecType: kCMVideoCodecType_H264, encoderSpecification: nil,
                                   imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil,
                                   refcon: nil, compressionSessionOut: &s)
        guard let s else {
            DispatchQueue.main.async { self.delegate?.transport(stateChanged: .failed("no H.264 encoder")) }
            return
        }
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_Baseline_AutoLevel)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: 120 as CFNumber)
        session = s
        let hello = helloJSON
        DispatchQueue.main.async {
            self.delegate?.transport(stateChanged: .connected)
            self.delegate?.transport(didReceive: hello, on: .ctl)
        }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now(), repeating: .milliseconds(16))
        t.setEventHandler { [weak self] in self?.tick() }
        t.resume()
        timer = t
    }

    private func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) / 1e6 }

    private func tick() {
        let t = now()
        guard dirty || t - lastFrameAt > 500 else { return }
        dirty = false
        lastFrameAt = t
        encodeFrame()
    }

    private func encodeFrame() {
        guard let session else { return }
        lock.lock()
        let x = px, y = py, held = !buttons.isEmpty, keys = st.keysDown, padBits = st.padButtons
        lock.unlock()
        var pb: CVPixelBuffer?
        let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [String: Any]() as CFDictionary]
        CVPixelBufferCreate(kCFAllocatorDefault, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                            attrs as CFDictionary, &pb)
        guard let p = pb else { return }
        CVPixelBufferLockBaseAddress(p, [])
        let yp = CVPixelBufferGetBaseAddressOfPlane(p, 0)!.assumingMemoryBound(to: UInt8.self)
        let ys = CVPixelBufferGetBytesPerRowOfPlane(p, 0)
        let bg = UInt8(30 + (keys * 20) % 150)
        for r in 0 ..< height { memset(yp + r * ys, Int32(bg), width) }
        // a bar per pressed gamepad button along the top
        for b in 0 ..< 17 where padBits & (1 << UInt32(b)) != 0 {
            for r in 0 ..< 12 { memset(yp + r * ys + b * 24, 235, 20) }
        }
        let half = held ? 20 : 12
        for r in max(0, y - half) ..< min(height, y + half) {
            let x0 = max(0, x - half), x1 = min(width, x + half)
            if x1 > x0 { memset(yp + r * ys + x0, 235, x1 - x0) }
        }
        let uv = CVPixelBufferGetBaseAddressOfPlane(p, 1)!.assumingMemoryBound(to: UInt8.self)
        let uvs = CVPixelBufferGetBytesPerRowOfPlane(p, 1)
        for r in 0 ..< height / 2 { memset(uv + r * uvs, 128, width) }
        CVPixelBufferUnlockBaseAddress(p, [])
        let pts = CMTime(value: frameNo, timescale: 60)
        frameNo += 1
        var props: CFDictionary?
        if forceKey {
            props = [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary
            forceKey = false
        }
        VTCompressionSessionEncodeFrame(session, imageBuffer: p, presentationTimeStamp: pts, duration: .invalid,
                                        frameProperties: props, infoFlagsOut: nil) { [weak self] status, _, sb in
            guard let self, status == noErr, let sb, let au = Self.annexB(sb) else { return }
            self.lock.lock()
            self.st.framesSent += 1
            self.lock.unlock()
            let time = pts.seconds
            DispatchQueue.main.async { self.delegate?.transport(didReceiveVideo: au, time: time) }
        }
    }

    /// Annex-B access unit of an encoded sample (SPS/PPS in band on keyframes, like the node's stream).
    public static func annexB(_ sb: CMSampleBuffer) -> Data? {
        guard let block = CMSampleBufferGetDataBuffer(sb) else { return nil }
        var len = 0
        var ptr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &len,
                                          dataPointerOut: &ptr) == kCMBlockBufferNoErr, let ptr else { return nil }
        let avcc = Data(bytes: ptr, count: len)
        var au = Data()
        let att = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = att?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false
        if !notSync, let fmt = CMSampleBufferGetFormatDescription(sb) {
            var count = 0
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil,
                                                               parameterSetSizeOut: nil, parameterSetCountOut: &count,
                                                               nalUnitHeaderLengthOut: nil)
            for k in 0 ..< count {
                var p: UnsafePointer<UInt8>?
                var n = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: k, parameterSetPointerOut: &p,
                                                                   parameterSetSizeOut: &n, parameterSetCountOut: nil,
                                                                   nalUnitHeaderLengthOut: nil)
                if let p {
                    au.append(contentsOf: [0, 0, 0, 1])
                    au.append(p, count: n)
                }
            }
        }
        au.append(H264.annexB(fromAVCC: avcc))
        return au
    }

    // MARK: what the app sends

    public func send(_ channel: ConsoleChannel, _ payload: ConsolePayload) {
        queue.async { [weak self] in self?.receive(channel, payload) }
    }

    private func receive(_ channel: ConsoleChannel, _ payload: ConsolePayload) {
        lock.lock()
        defer { lock.unlock() }
        switch (channel, payload) {
        case let (.input, .binary(d)) where d.count == 13:
            let x = Int(Int32(littleEndian: d[5 ..< 9].withUnsafeBytes { $0.loadUnaligned(as: Int32.self) }))
            let y = Int(Int32(littleEndian: d[9 ..< 13].withUnsafeBytes { $0.loadUnaligned(as: Int32.self) }))
            if d[0] == 1 { px = x; py = y } else { px += x; py += y }
            px = max(0, min(width - 1, px))
            py = max(0, min(height - 1, py))
            st.motions += 1
            dirty = true
        case let (.keys, .text(t)):
            guard let o = (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any],
                  let kind = o["t"] as? String else { return }
            switch kind {
            case "btn":
                let b = (o["b"] as? NSNumber)?.intValue ?? 0
                if o["down"] as? Bool == true {
                    buttons.insert(b)
                    switch b {
                    case 0: st.clicks += 1
                    case 2: st.rightClicks += 1
                    default: st.middleClicks += 1
                    }
                } else {
                    buttons.remove(b)
                }
            case "down":
                let code = o["code"] as? String ?? ""
                st.keysDown += 1
                st.lastKey = code
                if code.hasPrefix("Key") { st.typed += code.dropFirst(3).lowercased() }
            case "wheel":
                st.wheel += 1
            default:
                break
            }
            dirty = true
        case let (.pad, .binary(d)) where d.count == 16:
            st.pads += 1
            st.padButtons = UInt32(d[1]) | UInt32(d[2]) << 8 | UInt32(d[3]) << 16 | UInt32(d[4]) << 24
            dirty = true
        case let (.ctl, .text(t)):
            guard let o = (try? JSONSerialization.jsonObject(with: Data(t.utf8))) as? [String: Any],
                  let kind = o["t"] as? String else { return }
            if kind == "ping", let id = (o["id"] as? NSNumber)?.intValue {
                DispatchQueue.main.async { self.delegate?.transport(didReceive: "{\"t\":\"pong\",\"id\":\(id)}", on: .ctl) }
            } else if kind == "limits" {
                st.limits.append(t)
            }
        default:
            break
        }
    }
}
#endif
