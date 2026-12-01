import Foundation

/// Keyboard input for the console: the soft keyboard (UIKeyInput gives text), the key bar, and hardware keyboards
/// (UIKey HID usages). Everything ends up as DOM `code` names, which the node maps to the guest
/// (crates/horcrux-vm/src/console/hxc/keymap.rs; ci/ios/check-keycodes.py keeps both lists in step).
public enum KeyMap {
    /// Characters of the US layout -> key code + Shift (the guest applies its own layout to the codes, as with a
    /// physical US keyboard). Same table as client.html `CHARS`.
    public static let chars: [Character: (code: String, shift: Bool)] = {
        var m = [Character: (code: String, shift: Bool)]()
        for u in UInt8(ascii: "a") ... UInt8(ascii: "z") {
            let l = Character(UnicodeScalar(u)), code = "Key" + String(l).uppercased()
            m[l] = (code, false)
            m[Character(String(l).uppercased())] = (code, true)
        }
        for (i, c) in Array(")!@#$%^&*(").enumerated() {
            m[Character(String(i))] = ("Digit\(i)", false)
            m[c] = ("Digit\(i)", true)
        }
        let pairs: [(Character, Character, String)] = [
            ("-", "_", "Minus"), ("=", "+", "Equal"), ("[", "{", "BracketLeft"), ("]", "}", "BracketRight"),
            ("\\", "|", "Backslash"), (";", ":", "Semicolon"), ("'", "\"", "Quote"), (",", "<", "Comma"),
            (".", ">", "Period"), ("/", "?", "Slash"), ("`", "~", "Backquote"),
        ]
        for (a, b, code) in pairs {
            m[a] = (code, false)
            m[b] = (code, true)
        }
        m[" "] = ("Space", false)
        m["\n"] = ("Enter", false)
        m["\r"] = ("Enter", false)
        m["\t"] = ("Tab", false)
        return m
    }()

    /// Phone keyboards' "smart" punctuation, typed as plain ASCII.
    public static let smart: [Character: String] = [
        "\u{2018}": "'", "\u{2019}": "'", "\u{201c}": "\"", "\u{201d}": "\"", "\u{2013}": "-", "\u{2014}": "-",
        "\u{2026}": "...", "\u{00a0}": " ",
    ]

    public static let modifiers: [String: String] = [
        "ControlLeft": "Ctrl", "AltLeft": "Alt", "ShiftLeft": "Shift", "MetaLeft": "Win",
    ]

    /// The key bar above the soft keyboard (label, code; `cad` = Ctrl+Alt+Del), same order as the web client.
    public static let keyBar: [(label: String, code: String)] = {
        var k: [(String, String)] = [
            ("Esc", "Escape"), ("Tab", "Tab"), ("Ctrl", "ControlLeft"), ("Alt", "AltLeft"), ("Shift", "ShiftLeft"),
            ("Win", "MetaLeft"), ("\u{2190}", "ArrowLeft"), ("\u{2191}", "ArrowUp"), ("\u{2193}", "ArrowDown"),
            ("\u{2192}", "ArrowRight"), ("Home", "Home"), ("End", "End"), ("PgUp", "PageUp"), ("PgDn", "PageDown"),
            ("Ins", "Insert"), ("Del", "Delete"), ("\u{232b}", "Backspace"), ("\u{21b5}", "Enter"),
        ]
        for i in 1 ... 12 { k.append(("F\(i)", "F\(i)")) }
        k.append(("Ctrl+Alt+Del", "cad"))
        return k
    }()

    /// USB HID keyboard usages (page 7; `UIKey.keyCode` raw values) -> DOM codes, for iPad hardware keyboards.
    public static let hidUsage: [Int: String] = {
        var m = [Int: String]()
        for i in 0 ..< 26 { m[0x04 + i] = "Key" + String(Character(UnicodeScalar(UInt8(ascii: "A") + UInt8(i)))) }
        for i in 0 ..< 9 { m[0x1E + i] = "Digit\(i + 1)" }
        m[0x27] = "Digit0"
        let named: [Int: String] = [
            0x28: "Enter", 0x29: "Escape", 0x2A: "Backspace", 0x2B: "Tab", 0x2C: "Space", 0x2D: "Minus",
            0x2E: "Equal", 0x2F: "BracketLeft", 0x30: "BracketRight", 0x31: "Backslash", 0x32: "Backslash",
            0x33: "Semicolon", 0x34: "Quote", 0x35: "Backquote", 0x36: "Comma", 0x37: "Period", 0x38: "Slash",
            0x39: "CapsLock", 0x46: "PrintScreen", 0x47: "ScrollLock", 0x48: "Pause", 0x49: "Insert", 0x4A: "Home",
            0x4B: "PageUp", 0x4C: "Delete", 0x4D: "End", 0x4E: "PageDown", 0x4F: "ArrowRight", 0x50: "ArrowLeft",
            0x51: "ArrowDown", 0x52: "ArrowUp", 0x53: "NumLock", 0x54: "NumpadDivide", 0x55: "NumpadMultiply",
            0x56: "NumpadSubtract", 0x57: "NumpadAdd", 0x58: "NumpadEnter", 0x62: "Numpad0", 0x63: "NumpadDecimal",
            0x64: "IntlBackslash", 0x65: "ContextMenu", 0x87: "IntlRo", 0x89: "IntlYen",
            0xE0: "ControlLeft", 0xE1: "ShiftLeft", 0xE2: "AltLeft", 0xE3: "MetaLeft",
            0xE4: "ControlRight", 0xE5: "ShiftRight", 0xE6: "AltRight", 0xE7: "MetaRight",
        ]
        for (k, v) in named { m[k] = v }
        for i in 0 ..< 12 { m[0x3A + i] = "F\(i + 1)" }
        for i in 0 ..< 9 { m[0x59 + i] = "Numpad\(i + 1)" }
        return m
    }()
}

/// The soft keyboard and key bar: sticky modifiers (tap = once, tap again = locked, third tap = off), text typed as
/// key presses, Backspace for deletions.
public final class SoftKeyboard {
    public enum ModState: Equatable { case once, locked }
    public let input: ConsoleInput
    public private(set) var mods: [String: ModState] = [:]
    public private(set) var typed = 0, unmapped = 0
    /// Called when a modifier's state changes (the key bar redraws its button).
    public var onModifiersChanged: (() -> Void)?

    public init(input: ConsoleInput) { self.input = input }

    public func setMod(_ code: String, _ st: ModState?) {
        if let st {
            if mods[code] == nil { input.key(code, down: true) }
            mods[code] = st
        } else {
            if mods[code] != nil { input.key(code, down: false) }
            mods[code] = nil
        }
        onModifiersChanged?()
    }

    func releaseOnce() {
        for (c, s) in mods where s == .once { setMod(c, nil) }
    }

    public func releaseAll() {
        for c in mods.keys { setMod(c, nil) }
    }

    /// A key bar button.
    public func keyBarTap(_ code: String) {
        if code == "cad" {
            input.ctrlAltDel()
        } else if KeyMap.modifiers[code] != nil {
            switch mods[code] {
            case nil: setMod(code, .once)
            case .once: setMod(code, .locked)
            case .locked: setMod(code, nil)
            }
        } else {
            input.tapKey(code)
            typed += 1
            releaseOnce()
        }
    }

    public func type(_ text: String) {
        for c in text { typeChar(c) }
    }

    func typeChar(_ c: Character) {
        if let s = KeyMap.smart[c] {
            for x in s { typeChar(x) }
            return
        }
        guard let k = KeyMap.chars[c] else {
            unmapped += 1
            return
        }
        let shift = k.shift && mods["ShiftLeft"] == nil
        if shift { input.key("ShiftLeft", down: true) }
        input.tapKey(k.code)
        if shift { input.key("ShiftLeft", down: false) }
        typed += 1
        releaseOnce()
    }

    /// UIKeyInput `deleteBackward`.
    public func backspace() {
        input.tapKey("Backspace")
        typed += 1
        releaseOnce()
    }

    /// A hardware key (UIPress with a UIKey): sent as is, by its HID usage. Returns false for keys with no code.
    @discardableResult
    public func hardwareKey(hidUsage: Int, down: Bool) -> Bool {
        guard let code = KeyMap.hidUsage[hidUsage] else { return false }
        input.key(code, down: down)
        return true
    }
}
