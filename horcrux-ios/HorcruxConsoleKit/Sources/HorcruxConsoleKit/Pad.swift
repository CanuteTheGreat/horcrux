import Foundation

/// One gamepad's state in the W3C "standard" mapping the node expects (0 A, 1 B, 2 X, 3 Y, 4 LB, 5 RB, 6 LT, 7 RT,
/// 8 Back, 9 Start, 10 L3, 11 R3, 12-15 D-pad up/down/left/right, 16 Guide; axes 0/1 left stick, 2/3 right stick,
/// -1...1, y down). Used for the on-screen pad and for physical pads (GameController.framework, mapped in the app).
public struct PadState: Equatable, Sendable {
    public static let buttonCount = 17
    public var index: Int
    public var pressed: [Bool]
    /// Analog value of each button (0...1); only the triggers (6, 7) are sent as analog.
    public var values: [Double]
    public var axes: [Double]

    public init(index: Int = 0) {
        self.index = index
        pressed = Array(repeating: false, count: Self.buttonCount)
        values = Array(repeating: 0, count: Self.buttonCount)
        axes = [0, 0, 0, 0]
    }

    public mutating func set(button i: Int, pressed down: Bool, value: Double? = nil) {
        guard i >= 0, i < Self.buttonCount else { return }
        pressed[i] = down
        values[i] = max(0, min(1, value ?? (down ? 1 : 0)))
    }

    /// `[index u8][buttons u32 LE][lx ly rx ry i16 LE][lt rt u8][0]`, 16 bytes (client.html `padBytes`).
    public func bytes() -> Data {
        var d = Data(count: 16)
        d[0] = UInt8(index & 3)
        var bits: UInt32 = 0
        for (i, p) in pressed.enumerated() where i < 32 && p { bits |= (1 << UInt32(i)) }
        withUnsafeBytes(of: bits.littleEndian) { d.replaceSubrange(1 ..< 5, with: $0) }
        for a in 0 ..< 4 {
            let v = a < axes.count ? axes[a] : 0
            let i16 = Int16(max(-32768, min(32767, (v * 32767).rounded())))
            withUnsafeBytes(of: i16.littleEndian) { d.replaceSubrange((5 + a * 2) ..< (7 + a * 2), with: $0) }
        }
        d[13] = UInt8(max(0, min(255, (255 * values[6]).rounded())))
        d[14] = UInt8(max(0, min(255, (255 * values[7]).rounded())))
        return d
    }

    /// Stick position from a touch inside a round stick control: offset from the centre divided by the radius,
    /// clamped to the unit circle (the on-screen pad's sticks).
    public static func stick(dx: Double, dy: Double, radius: Double) -> (x: Double, y: Double, magnitude: Double) {
        guard radius > 0 else { return (0, 0, 0) }
        var x = dx / radius, y = dy / radius
        let n = (x * x + y * y).squareRoot()
        if n > 1 { x /= n; y /= n }
        return (x, y, n)
    }
}

/// When the on-screen gamepad shows (node setting `mobile.virtual_gamepad`, user switch wins).
public func virtualGamepadVisible(setting: AutoSwitch, userChoice: Bool?, hello: SessionHello?, physicalPads: Int) -> Bool {
    if let userChoice { return userChoice }
    switch setting {
    case .on: return true
    case .off: return false
    case .auto: return hello?.profile == "gaming" && hello?.gamepad == true && physicalPads == 0
    }
}

/// First pad slot not taken by a physical pad (the on-screen pad must not collide with one).
public func freePadIndex(used: Set<Int>) -> Int {
    for i in 0 ..< 4 where !used.contains(i) { return i }
    return 3
}
