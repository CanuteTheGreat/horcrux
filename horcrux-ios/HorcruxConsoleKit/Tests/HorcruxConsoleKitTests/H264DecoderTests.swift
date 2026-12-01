#if canImport(VideoToolbox)
import CoreMedia
import CoreVideo
@testable import HorcruxConsoleKit
import VideoToolbox
import XCTest

/// Real VideoToolbox round trip: frames encoded with VTCompressionSession (H.264 baseline, real time, no B-frames,
/// like the node's encoders), turned into Annex-B access units as the transport delivers them, decoded by
/// `H264Decoder`, and checked pixel by pixel (a colour per frame).
final class H264DecoderTests: XCTestCase {
    static func pixelBuffer(w: Int, h: Int, y: UInt8) -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [String: Any]() as CFDictionary]
        CVPixelBufferCreate(kCFAllocatorDefault, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                            attrs as CFDictionary, &pb)
        let p = pb!
        CVPixelBufferLockBaseAddress(p, [])
        let yp = CVPixelBufferGetBaseAddressOfPlane(p, 0)!.assumingMemoryBound(to: UInt8.self)
        let ys = CVPixelBufferGetBytesPerRowOfPlane(p, 0)
        for r in 0 ..< h { memset(yp + r * ys, Int32(y), w) }
        let uv = CVPixelBufferGetBaseAddressOfPlane(p, 1)!.assumingMemoryBound(to: UInt8.self)
        let uvs = CVPixelBufferGetBytesPerRowOfPlane(p, 1)
        for r in 0 ..< h / 2 { memset(uv + r * uvs, 128, w) }
        CVPixelBufferUnlockBaseAddress(p, [])
        return p
    }

    static func encode(frames: Int, w: Int, h: Int) throws -> [Data] {
        var session: VTCompressionSession?
        guard VTCompressionSessionCreate(allocator: nil, width: Int32(w), height: Int32(h), codecType: kCMVideoCodecType_H264,
                                         encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
                                         outputCallback: nil, refcon: nil, compressionSessionOut: &session) == noErr,
            let session
        else { throw XCTSkip("no H.264 encoder here") }
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_Baseline_AutoLevel)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: 30 as CFNumber)
        var out = [Data]()
        for i in 0 ..< frames {
            let pb = pixelBuffer(w: w, h: h, y: UInt8(40 + (i * 6) % 180))
            let pts = CMTime(value: CMTimeValue(i), timescale: 60)
            VTCompressionSessionEncodeFrame(session, imageBuffer: pb, presentationTimeStamp: pts, duration: .invalid,
                                            frameProperties: nil, infoFlagsOut: nil) { status, _, sb in
                guard status == noErr, let sb, let block = CMSampleBufferGetDataBuffer(sb) else { return }
                var len = 0
                var ptr: UnsafeMutablePointer<CChar>?
                CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &len, dataPointerOut: &ptr)
                let avcc = Data(bytes: ptr!, count: len)
                var au = Data()
                // keyframes carry SPS/PPS in band, as the node's stream does
                let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let notSync = attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false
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
                        au.append(contentsOf: [0, 0, 0, 1])
                        au.append(p!, count: n)
                    }
                }
                au.append(H264.annexB(fromAVCC: avcc))
                out.append(au)
            }
        }
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        VTCompressionSessionInvalidate(session)
        return out
    }

    static func lumaCentre(_ p: CVPixelBuffer) -> UInt8 {
        CVPixelBufferLockBaseAddress(p, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(p, .readOnly) }
        let yp = CVPixelBufferGetBaseAddressOfPlane(p, 0)!.assumingMemoryBound(to: UInt8.self)
        let ys = CVPixelBufferGetBytesPerRowOfPlane(p, 0)
        return yp[(CVPixelBufferGetHeightOfPlane(p, 0) / 2) * ys + CVPixelBufferGetWidthOfPlane(p, 0) / 2]
    }

    func testDecodesEveryFrameWithTheRightPicture() throws {
        let aus = try Self.encode(frames: 60, w: 640, h: 360)
        XCTAssertEqual(aus.count, 60)
        let dec = H264Decoder()
        var lumas = [UInt8]()
        dec.onFrame = { pb, _ in lumas.append(Self.lumaCentre(pb)) }
        var ms = [Double]()
        for (i, au) in aus.enumerated() {
            dec.decode(annexB: au, pts: CMTime(value: CMTimeValue(i), timescale: 60))
            ms.append(dec.lastDecodeMs)
        }
        XCTAssertEqual(dec.framesDecoded, 60)
        XCTAssertEqual(dec.decodeErrors, 0)
        XCTAssertEqual(dec.width, 640)
        XCTAssertEqual(dec.height, 360)
        XCTAssertEqual(dec.sessionsCreated, 1)
        for (i, l) in lumas.enumerated() {
            let want = Int(40 + (i * 6) % 180)
            XCTAssertLessThan(abs(Int(l) - want), 12, "frame \(i): luma \(l), want \(want)")
        }
        let sorted = ms.sorted()
        print("HXC-IOS-DECODE frames=\(dec.framesDecoded) median_ms=\(sorted[sorted.count / 2]) max_ms=\(sorted.last!)")
        // a displayable sample for AVSampleBufferDisplayLayer
        var shown: CMSampleBuffer?
        dec.onFrame = { pb, pts in shown = H264Decoder.displaySample(pb, pts: pts) }
        dec.decode(annexB: aus[0], pts: .zero)
        XCTAssertNotNil(shown)
    }

    func testNothingBeforeTheFirstKeyframeAndResizeMakesANewSession() throws {
        let a = try Self.encode(frames: 3, w: 320, h: 240)
        let b = try Self.encode(frames: 3, w: 640, h: 480)
        let dec = H264Decoder()
        XCTAssertFalse(dec.decode(annexB: H264.annexB(H264.nalUnits(a[1])), pts: .zero), "a P-frame without SPS/PPS")
        for au in a { dec.decode(annexB: au, pts: .zero) }
        XCTAssertEqual(dec.width, 320)
        for au in b { dec.decode(annexB: au, pts: .zero) }
        XCTAssertEqual(dec.width, 640)
        XCTAssertEqual(dec.framesDecoded, 6)
    }
}
#endif
