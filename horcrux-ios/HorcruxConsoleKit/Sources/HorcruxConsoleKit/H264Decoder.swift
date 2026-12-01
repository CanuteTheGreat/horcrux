#if canImport(VideoToolbox)
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// Hardware H.264 decode with VideoToolbox (low latency: real-time session, synchronous decode, no reordering since
/// the node's encoders send no B-frames). Feed it Annex-B access units; it keeps SPS/PPS, re-creates the session when
/// they change (a guest mode switch), and hands each picture to `onFrame` (the console view enqueues it on an
/// AVSampleBufferDisplayLayer with "display immediately").
public final class H264Decoder {
    public var onFrame: ((CVPixelBuffer, CMTime) -> Void)?
    public private(set) var framesDecoded = 0
    public private(set) var decodeErrors = 0
    public private(set) var sessionsCreated = 0
    /// Time the last decode call took (ms).
    public private(set) var lastDecodeMs = 0.0
    public private(set) var width = 0
    public private(set) var height = 0

    private var sps: Data?
    private var pps: Data?
    private var format: CMVideoFormatDescription?
    private var session: VTDecompressionSession?
    private var needSession = false

    public init() {}

    deinit { invalidate() }

    public func invalidate() {
        if let s = session {
            VTDecompressionSessionWaitForAsynchronousFrames(s)
            VTDecompressionSessionInvalidate(s)
        }
        session = nil
    }

    private func makeFormat() -> CMVideoFormatDescription? {
        guard let sps, let pps else { return nil }
        var fmt: CMFormatDescription?
        let st: OSStatus = sps.withUnsafeBytes { s in
            pps.withUnsafeBytes { p in
                let ptrs: [UnsafePointer<UInt8>] = [
                    s.bindMemory(to: UInt8.self).baseAddress!, p.bindMemory(to: UInt8.self).baseAddress!,
                ]
                let sizes = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: 2, parameterSetPointers: ptrs,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fmt
                )
            }
        }
        return st == noErr ? fmt : nil
    }

    private func makeSession() -> Bool {
        guard let fmt = makeFormat() else { return false }
        let dims = CMVideoFormatDescriptionGetDimensions(fmt)
        width = Int(dims.width)
        height = Int(dims.height)
        if let s = session, VTDecompressionSessionCanAcceptFormatDescription(s, formatDescription: fmt) {
            format = fmt
            return true
        }
        invalidate()
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelBufferIOSurfacePropertiesKey: [String: Any]() as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: true,
        ]
        var s: VTDecompressionSession?
        let st = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault, formatDescription: fmt, decoderSpecification: nil,
            imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &s
        )
        guard st == noErr, let s else { return false }
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = s
        format = fmt
        sessionsCreated += 1
        return true
    }

    /// Decode one access unit (Annex-B). Returns true when a picture came out of it.
    @discardableResult
    public func decode(annexB: Data, pts: CMTime) -> Bool {
        var slices = [Data]()
        for n in H264.nalUnits(annexB) {
            switch H264.type(n) {
            case H264.NalType.sps.rawValue:
                if n != sps { sps = n; needSession = true }
            case H264.NalType.pps.rawValue:
                if n != pps { pps = n; needSession = true }
            case H264.NalType.slice.rawValue, H264.NalType.idr.rawValue:
                slices.append(n)
            default:
                break
            }
        }
        if needSession || session == nil {
            guard sps != nil, pps != nil else { return false } // no picture before the first keyframe
            guard makeSession() else { decodeErrors += 1; return false }
            needSession = false
        }
        guard !slices.isEmpty, let session, let format else { return false }
        let data = H264.avcc(slices)
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: data.count,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0, dataLength: data.count,
            flags: 0, blockBufferOut: &block
        ) == kCMBlockBufferNoErr, let block else { decodeErrors += 1; return false }
        _ = data.withUnsafeBytes {
            CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0,
                                          dataLength: data.count)
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var size = data.count
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format, sampleCount: 1,
            sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1, sampleSizeArray: &size,
            sampleBufferOut: &sample
        ) == noErr, let sample else { decodeErrors += 1; return false }
        let t0 = DispatchTime.now().uptimeNanoseconds
        var got = false
        var info = VTDecodeInfoFlags()
        let st = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], infoFlagsOut: &info) {
            [weak self] status, _, image, pts, _ in
            guard let self else { return }
            if status == noErr, let image {
                got = true
                self.framesDecoded += 1
                self.onFrame?(image, pts)
            } else if status != noErr {
                self.decodeErrors += 1
            }
        }
        VTDecompressionSessionWaitForAsynchronousFrames(session)
        lastDecodeMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1e6
        if st == kVTInvalidSessionErr {
            // the app went to the background (the hardware decoder was taken away): start over at the next keyframe
            invalidate()
            needSession = true
        }
        if st != noErr { decodeErrors += 1 }
        return got
    }

    /// A ready-to-show sample for AVSampleBufferDisplayLayer, marked "display immediately" (no presentation clock:
    /// an interactive console shows every picture the moment it is decoded).
    public static func displaySample(_ image: CVPixelBuffer, pts: CMTime) -> CMSampleBuffer? {
        var fmt: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(allocator: kCFAllocatorDefault, imageBuffer: image,
                                                           formatDescriptionOut: &fmt) == noErr, let fmt
        else { return nil }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(allocator: kCFAllocatorDefault, imageBuffer: image,
                                                       formatDescription: fmt, sampleTiming: &timing,
                                                       sampleBufferOut: &sample) == noErr, let sample
        else { return nil }
        if let arr = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true), CFArrayGetCount(arr) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(arr, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
        }
        return sample
    }
}
#endif
