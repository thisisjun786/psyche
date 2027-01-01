// SPDX-License-Identifier: AGPL-3.0-only
import ApplicationServices

/// One accessibility element. Two of them are equal when they stand for the same thing.
struct Node: Hashable {
    let ref: AXUIElement

    static func == (a: Node, b: Node) -> Bool { CFEqual(a.ref, b.ref) }
    func hash(into hasher: inout Hasher) { hasher.combine(CFHash(ref)) }

    static func app(_ pid: pid_t) -> Node { Node(ref: AXUIElementCreateApplication(pid)) }

    init(ref: AXUIElement) { self.ref = ref }

    init?(_ value: CFTypeRef?) {
        guard let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        ref = unsafeDowncast(value, to: AXUIElement.self)
    }

    var pid: pid_t {
        var pid: pid_t = 0
        AXUIElementGetPid(ref, &pid)
        return pid
    }

    /// `nil` when the element has no such value. Throws when the element or
    /// its app can no longer say.
    func get(_ name: String) throws(Fail) -> CFTypeRef? {
        var value: CFTypeRef?
        switch AXUIElementCopyAttributeValue(ref, name as CFString, &value) {
        case .success: return value
        case .invalidUIElement: throw .gone
        case .cannotComplete: throw .late
        case .apiDisabled: throw notAllowed
        default: return nil
        }
    }

    /// Several values in one question. A missing one is left out.
    func get(_ names: [String]) throws(Fail) -> [String: CFTypeRef] {
        let (found, late) = try read(names)
        guard late.isEmpty else { throw .late }
        return found
    }

    /// The same, with the names of those that the app was too late to tell.
    func read(_ names: [String]) throws(Fail) -> (found: [String: CFTypeRef], late: Set<String>) {
        var values: CFArray?
        switch AXUIElementCopyMultipleAttributeValues(ref, names as CFArray, [], &values) {
        case .success: break
        case .invalidUIElement: throw .gone
        case .cannotComplete: throw .late
        case .apiDisabled: throw notAllowed
        default: return ([:], [])
        }
        return Self.sort(names, values as? [CFTypeRef] ?? [])
    }

    /// An error stands in the place of its value.
    static func sort(_ names: [String], _ values: [CFTypeRef]) -> (found: [String: CFTypeRef], late: Set<String>) {
        var found: [String: CFTypeRef] = [:]
        var late: Set<String> = []
        for (name, value) in zip(names, values) {
            let type = CFGetTypeID(value)
            if type == CFNullGetTypeID() { continue }
            if type == AXValueGetTypeID() {
                let value = unsafeDowncast(value, to: AXValue.self)
                if AXValueGetType(value) == .axError {
                    var error = AXError.success
                    if AXValueGetValue(value, .axError, &error), error == .cannotComplete { late.insert(name) }
                    continue
                }
            }
            found[name] = value
        }
        return (found, late)
    }

    func text(_ name: String) throws(Fail) -> String? { string(try get(name)) }
    func truth(_ name: String) throws(Fail) -> Bool { (try get(name) as? Bool) == true }
    func node(_ name: String) throws(Fail) -> Node? { Node(try get(name)) }
    func nodes(_ name: String) throws(Fail) -> [Node] { list(try get(name)) }

    func range(_ name: String) throws(Fail) -> CFRange? {
        guard let value = try get(name), CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
        var range = CFRange()
        return AXValueGetValue(unsafeDowncast(value, to: AXValue.self), .cfRange, &range) ? range : nil
    }

    func count(_ name: String) -> Int {
        var count: CFIndex = 0
        return AXUIElementGetAttributeValueCount(ref, name as CFString, &count) == .success ? count : 0
    }

    func can(_ action: String) -> Bool {
        var names: CFArray?
        guard AXUIElementCopyActionNames(ref, &names) == .success else { return false }
        return (names as? [String])?.contains(action) == true
    }

    func settable(_ name: String) -> Bool {
        var settable: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(ref, name as CFString, &settable) == .success && settable.boolValue
    }

    func set(_ name: String, _ value: CFTypeRef) -> AXError {
        AXUIElementSetAttributeValue(ref, name as CFString, value)
    }

    func perform(_ action: String) -> AXError {
        AXUIElementPerformAction(ref, action as CFString)
    }

    /// Where it stands, from the top left corner of the main screen.
    func frame() throws(Fail) -> CGRect? {
        let values = try get(["AXPosition", "AXSize"])
        guard let origin = point(values["AXPosition"]), let size = size(values["AXSize"]) else { return nil }
        return CGRect(origin: origin, size: size)
    }
}

let notAllowed = Fail.refused(
    "the app that shows this desktop may not use Accessibility. The person allows it in System Settings, Privacy & Security")

func list(_ value: CFTypeRef?) -> [Node] {
    (value as? [CFTypeRef])?.compactMap { Node($0) } ?? []
}

func string(_ value: CFTypeRef?) -> String? {
    switch value {
    case let text as String: text
    case let text as NSAttributedString: text.string
    case let address as URL: address.absoluteString
    default: nil
    }
}

private func point(_ value: CFTypeRef?) -> CGPoint? {
    guard let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
    var point = CGPoint.zero
    return AXValueGetValue(unsafeDowncast(value, to: AXValue.self), .cgPoint, &point) ? point : nil
}

func size(_ value: CFTypeRef?) -> CGSize? {
    guard let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
    var size = CGSize.zero
    return AXValueGetValue(unsafeDowncast(value, to: AXValue.self), .cgSize, &size) ? size : nil
}
