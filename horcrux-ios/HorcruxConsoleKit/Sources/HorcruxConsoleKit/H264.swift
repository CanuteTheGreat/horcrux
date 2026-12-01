import Foundation

/// H.264 Annex-B framing (the shared core hands the app one access unit at a time, start-code delimited, as WebRTC
/// depacketizes it). Pure functions, tested on any platform; the VideoToolbox decoder is in H264Decoder.swift.
public enum H264 {
    public enum NalType: UInt8 {
        case slice = 1, idr = 5, sei = 6, sps = 7, pps = 8, aud = 9
    }

    /// NAL units of an Annex-B buffer, without their start codes (3- or 4-byte), empty units dropped.
    public static func nalUnits(_ data: Data) -> [Data] {
        let b = [UInt8](data)
        var starts = [(start: Int, payload: Int)]()
        var i = 0
        while i + 2 < b.count {
            if b[i] == 0, b[i + 1] == 0 {
                if b[i + 2] == 1 {
                    starts.append((i, i + 3))
                    i += 3
                    continue
                }
                if i + 3 < b.count, b[i + 2] == 0, b[i + 3] == 1 {
                    starts.append((i, i + 4))
                    i += 4
                    continue
                }
            }
            i += 1
        }
        var out = [Data]()
        for (k, s) in starts.enumerated() {
            let end = k + 1 < starts.count ? starts[k + 1].start : b.count
            if end > s.payload { out.append(Data(b[s.payload ..< end])) }
        }
        return out
    }

    public static func type(_ nal: Data) -> UInt8 { nal.first.map { $0 & 0x1F } ?? 0 }

    /// Length-prefixed (AVCC, 4-byte big-endian) form of NAL units, what VideoToolbox wants in a sample.
    public static func avcc(_ nals: [Data]) -> Data {
        var d = Data()
        for n in nals {
            var len = UInt32(n.count).bigEndian
            withUnsafeBytes(of: &len) { d.append(contentsOf: $0) }
            d.append(n)
        }
        return d
    }

    /// Annex-B from AVCC (the encoder side of the tests, and frames a VideoToolbox encoder produces).
    public static func annexB(fromAVCC d: Data, lengthSize: Int = 4) -> Data {
        let b = [UInt8](d)
        var out = Data()
        var i = 0
        while i + lengthSize <= b.count {
            var n = 0
            for k in 0 ..< lengthSize { n = (n << 8) | Int(b[i + k]) }
            i += lengthSize
            guard n > 0, i + n <= b.count else { break }
            out.append(contentsOf: [0, 0, 0, 1])
            out.append(contentsOf: b[i ..< i + n])
            i += n
        }
        return out
    }

    public static func annexB(_ nals: [Data]) -> Data {
        var out = Data()
        for n in nals {
            out.append(contentsOf: [0, 0, 0, 1])
            out.append(n)
        }
        return out
    }
}
