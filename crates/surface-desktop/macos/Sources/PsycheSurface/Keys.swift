// SPDX-License-Identifier: AGPL-3.0-only
import Carbon.HIToolbox
import CoreGraphics

enum Keys {
    private static let named: [String: Int] = [
        "Backspace": kVK_Delete, "Tab": kVK_Tab, "Enter": kVK_Return, "Escape": kVK_Escape,
        "PageUp": kVK_PageUp, "PageDown": kVK_PageDown, "End": kVK_End, "Home": kVK_Home,
        "ArrowLeft": kVK_LeftArrow, "ArrowUp": kVK_UpArrow, "ArrowRight": kVK_RightArrow,
        "ArrowDown": kVK_DownArrow, "Insert": kVK_Help, "Delete": kVK_ForwardDelete, "Space": kVK_Space,
        "F1": kVK_F1, "F2": kVK_F2, "F3": kVK_F3, "F4": kVK_F4, "F5": kVK_F5, "F6": kVK_F6,
        "F7": kVK_F7, "F8": kVK_F8, "F9": kVK_F9, "F10": kVK_F10, "F11": kVK_F11, "F12": kVK_F12,
    ]

    struct Stroke: Equatable {
        var code: CGKeyCode
        var flags: CGEventFlags
        /// The character that is meant. A Korean or Japanese input method would
        /// make another one of the key alone. A shortcut has none.
        var text: String?
    }

    /// The stroke for a key, or `nil` for one that nobody knows.
    @MainActor
    static func stroke(_ key: String, with modifiers: [Act.Modifier]) -> Stroke? {
        var flags = CGEventFlags()
        for modifier in modifiers {
            switch modifier {
            case .alt: flags.insert(.maskAlternate)
            case .control: flags.insert(.maskControl)
            case .meta: flags.insert(.maskCommand)
            case .shift: flags.insert(.maskShift)
            }
        }
        if let code = named[key] { return Stroke(code: CGKeyCode(code), flags: flags) }
        if key == " ", let code = named["Space"] { return Stroke(code: CGKeyCode(code), flags: flags) }
        guard key.count == 1, key.unicodeScalars.allSatisfy({ !$0.properties.isControl }) else { return nil }
        guard let (code, shift) = find(key) ?? find(key.lowercased()) else {
            return Stroke(code: 0, flags: flags, text: key)
        }
        // Meta with S means the key without Shift. A sign such as } has no other way.
        if shift, modifiers.isEmpty || key == key.lowercased() { flags.insert(.maskShift) }
        let text: String? =
            switch modifiers {
            case []: key
            case [.shift] where key.lowercased() != key.uppercased(): key.uppercased()
            default: nil
            }
        return Stroke(code: code, flags: flags, text: text)
    }

    /// The key of a character. With a Korean or Japanese keyboard chosen this
    /// reads the Latin one beside it, which also decides the shortcuts.
    @MainActor
    private static func find(_ character: String) -> (CGKeyCode, shift: Bool)? {
        guard let source = TISCopyCurrentASCIICapableKeyboardLayoutInputSource()?.takeRetainedValue(),
            let property = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData)
        else { return nil }
        let layout = Unmanaged<CFData>.fromOpaque(property).takeUnretainedValue()
        guard let bytes = CFDataGetBytePtr(layout) else { return nil }
        return bytes.withMemoryRebound(to: UCKeyboardLayout.self, capacity: 1) { layout in
            for shift in [false, true] {
                for code in UInt16(0)..<128 {
                    var dead: UInt32 = 0
                    var length = 0
                    var characters = [UniChar](repeating: 0, count: 4)
                    let held = shift ? UInt32(shiftKey >> 8) : 0
                    let status = UCKeyTranslate(
                        layout, code, UInt16(kUCKeyActionDown), held, UInt32(LMGetKbdType()),
                        OptionBits(kUCKeyTranslateNoDeadKeysMask), &dead, characters.count, &length, &characters)
                    if status == noErr, length > 0,
                        String(utf16CodeUnits: characters, count: length) == character
                    {
                        return (code, shift)
                    }
                }
            }
            return nil
        }
    }

    /// Pieces that one event can carry. No character is cut in two.
    static func pieces(_ text: String) -> [String] {
        var pieces: [String] = []
        var piece = ""
        for character in text {
            let line = character == "\n" || character == "\r\n" || character == "\t"
            if line || piece.utf16.count + String(character).utf16.count > 20 {
                if !piece.isEmpty { pieces.append(piece) }
                piece = ""
            }
            if line { pieces.append(character == "\t" ? "\t" : "\n") } else { piece.append(character) }
        }
        if !piece.isEmpty { pieces.append(piece) }
        return pieces
    }
}

extension Unicode.Scalar.Properties {
    fileprivate var isControl: Bool { generalCategory == .control }
}
