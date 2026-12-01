import Foundation
@testable import HorcruxConsoleKit
import XCTest

final class RecordingSink: ConsoleChannelSink {
    var sent: [(ConsoleChannel, ConsolePayload)] = []
    func send(_ channel: ConsoleChannel, _ payload: ConsolePayload) { sent.append((channel, payload)) }
    func texts(_ c: ConsoleChannel) -> [String] {
        sent.compactMap { ch, p in
            if ch == c, case let .text(t) = p { return t }
            return nil
        }
    }

    func binaries(_ c: ConsoleChannel) -> [Data] {
        sent.compactMap { ch, p in
            if ch == c, case let .binary(d) = p { return d }
            return nil
        }
    }

    /// keys channel as compact strings: "down:KeyA", "up:KeyA", "btn0+", "btn0-", "wheel:0,1"
    func keyLog() -> [String] {
        texts(.keys).map { t in
            let o = try! JSONSerialization.jsonObject(with: Data(t.utf8)) as! [String: Any]
            switch o["t"] as! String {
            case "down": return "down:\(o["code"]!)"
            case "up": return "up:\(o["code"]!)"
            case "btn": return "btn\(o["b"]!)\((o["down"] as! Bool) ? "+" : "-")"
            case "wheel": return "wheel:\(o["dx"]!),\(o["dy"]!)"
            default: return t
            }
        }
    }

    /// absolute motions as (x, y)
    func motions() -> [(Int32, Int32, UInt8)] {
        binaries(.input).map { d in
            let x = d[5 ..< 9].withUnsafeBytes { $0.loadUnaligned(as: Int32.self) }.littleEndian
            let y = d[9 ..< 13].withUnsafeBytes { $0.loadUnaligned(as: Int32.self) }.littleEndian
            return (x, y, d[0])
        }
    }

    func clear() { sent.removeAll() }
}

func fixture(_ name: String) -> Data {
    let url = Bundle.module.url(forResource: name, withExtension: nil, subdirectory: "Fixtures")!
    return try! Data(contentsOf: url)
}

func helloText(_ mutate: (inout [String: Any]) -> Void = { _ in }) -> String {
    var o = try! JSONSerialization.jsonObject(with: fixture("hello-desktop.json")) as! [String: Any]
    mutate(&o)
    return String(decoding: try! JSONSerialization.data(withJSONObject: o), as: UTF8.self)
}

func mobileSettings(_ mutate: (inout [String: Any]) -> Void = { _ in }) -> MobileSettings {
    let o = try! JSONSerialization.jsonObject(with: fixture("hello-desktop.json")) as! [String: Any]
    var m = o["mobile"] as! [String: Any]
    mutate(&m)
    return try! JSONDecoder().decode(MobileSettings.self, from: JSONSerialization.data(withJSONObject: m))
}
