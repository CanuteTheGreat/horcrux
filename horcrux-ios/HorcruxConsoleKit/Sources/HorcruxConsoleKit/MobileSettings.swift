import Foundation

/// How a finger drives the guest's pointer (horcrux-common `TouchMode`).
public enum TouchMode: String, Codable, Sendable {
    /// The finger is the pointer: a tap clicks where it lands.
    case touch
    /// The screen is a trackpad moving an on-screen pointer; a tap clicks where the pointer is.
    case trackpad
}

/// On, off or decided by the device (horcrux-common `AutoSwitch`).
public enum AutoSwitch: String, Codable, Sendable {
    case auto, on, off
}

/// The node's `[console] mobile` settings, as they arrive in the session hello (`hello.mobile`). The node owns every
/// value and its default (horcrux-common/src/console.rs `MobileSettings`); the app never carries its own copy, so a
/// changed node setting reaches every client. Touch input stays off until a hello with these settings arrived.
public struct MobileSettings: Codable, Equatable, Sendable {
    public var touchMode: TouchMode
    public var trackpadSpeedPct: Int
    public var tapMaxMs: Int
    public var tapSlopPx: Int
    public var doubleTapMs: Int
    public var scrollStepPx: Int
    public var maxZoomPct: Int
    public var virtualGamepad: AutoSwitch
    public var keyBar: Bool
    public var dataSaver: AutoSwitch
    public var dataSaverMaxKbps: Int
    public var dataSaverMaxFps: Int

    enum CodingKeys: String, CodingKey {
        case touchMode = "touch_mode"
        case trackpadSpeedPct = "trackpad_speed_pct"
        case tapMaxMs = "tap_max_ms"
        case tapSlopPx = "tap_slop_px"
        case doubleTapMs = "double_tap_ms"
        case scrollStepPx = "scroll_step_px"
        case maxZoomPct = "max_zoom_pct"
        case virtualGamepad = "virtual_gamepad"
        case keyBar = "key_bar"
        case dataSaver = "data_saver"
        case dataSaverMaxKbps = "data_saver_max_kbps"
        case dataSaverMaxFps = "data_saver_max_fps"
    }
}

/// The ctl `hello` the node sends when the session is up (fields the app uses; unknown fields are ignored).
public struct SessionHello: Decodable, Equatable, Sendable {
    public var codec: String?
    public var encoder: String?
    public var profile: String?
    public var width: Int?
    public var height: Int?
    /// Input allowed (false = view only).
    public var input: Bool?
    /// Gaming profile with guest tools: relative pointer motion.
    public var relative: Bool?
    public var gamepad: Bool?
    public var clipboard: Bool?
    public var resize: Bool?
    public var mobile: MobileSettings?
    /// The node records this session (the VM's setting): shown all the time.
    public var recording: Bool?
    /// The node and the guest offer file/drive transfer (C5).
    public var files: Bool?
    /// The guest's printer prints to this client (C5).
    public var print: Bool?

    public var viewOnly: Bool { input == false }
    public var relativePointer: Bool { profile == "gaming" && relative == true }
}
