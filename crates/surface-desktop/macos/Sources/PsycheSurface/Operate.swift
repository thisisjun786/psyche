// SPDX-License-Identifier: AGPL-3.0-only
import AppKit
import ApplicationServices

/// The acts that may send nothing more, by the numbers of their requests.
final class Stops: @unchecked Sendable {
    private let lock = NSLock()
    private var acts: Set<UInt64> = []
    private var last: UInt64 = 0

    /// An act that has ended needs no stop any more.
    func stop(_ act: UInt64) { lock.withLock { if act > last { acts.insert(act) } } }
    func has(_ act: UInt64) -> Bool { lock.withLock { acts.contains(act) } }

    /// Requests run in the order of their numbers.
    func ended(_ act: UInt64) {
        lock.withLock {
            last = max(last, act)
            acts.remove(act)
        }
    }
}

/// The way out for every input. It stops as soon as the person takes over, or
/// when the asking side wants no more of it.
final class Input {
    private let person: Person
    private let since: UInt64
    private let stopped: () -> Bool
    /// Whether anything has left.
    private(set) var begun = false

    init(_ person: Person, since: UInt64, stopped: @escaping () -> Bool = { false }) {
        (self.person, self.since, self.stopped) = (person, since, stopped)
    }

    /// Asked right before each input.
    func may() throws(Fail) {
        guard person.count == since, !stopped() else { throw .yielded(begun: begun) }
        begun = true
    }

    func perform(_ action: String, on node: Node) throws(Fail) {
        try may()
        try Self.check(node.perform(action))
    }

    /// Whether the element took the value.
    func set(_ name: String, _ value: CFTypeRef, on node: Node) throws(Fail) -> Bool {
        try may()
        let answer = node.set(name, value)
        switch answer {
        case .success: return true
        case .attributeUnsupported, .illegalArgument, .notImplemented, .noValue: return false
        default:
            try Self.check(answer)
            return false
        }
    }

    private static func check(_ answer: AXError) throws(Fail) {
        switch answer {
        case .success: return
        case .invalidUIElement: throw .gone
        case .apiDisabled: throw notAllowed
        case .actionUnsupported, .attributeUnsupported, .notImplemented, .illegalArgument:
            throw .refused("the element does not do this")
        // An app answers late when it is busy with what it was just told.
        default: throw .unknown("the app gave no clear answer (\(answer.rawValue))")
        }
    }

    /// Sends events to one app, or to whatever the system picks.
    func post(_ events: [CGEvent?], to pid: pid_t?) throws(Fail) {
        try may()
        for case let event? in events {
            event.setIntegerValueField(.eventSourceUserData, value: ownInput)
            if let pid { event.postToPid(pid) } else { event.post(tap: .cghidEventTap) }
        }
    }
}

extension Desktop {
    func operate(_ act: Act, in number: Int?, _ input: Input) async throws -> ActDone {
        let window = try number.map { number throws(Fail) in try open(number) }
        if window == nil, !AXIsProcessTrusted() { throw notAllowed }
        let scope = Scope(number: number ?? 0, window: window)
        let before = openDialog(scope)
        do {
            switch act {
            case .click(let at, let button, let count):
                try await click(at, button, count, scope, input)
            case .type(let text, let into, let replace):
                let field = try into.map { name throws(Fail) in try names.find(name, in: scope.number) }
                try await type(text, into: field, replace: replace, scope, input)
            case .press(let key, let modifiers):
                guard let stroke = await Keys.stroke(key, with: modifiers) else {
                    throw Fail.refused("there is no key \(key)")
                }
                let pid = try await keyboard(scope, input)
                if let text = stroke.text, let field = try (pid.map(Node.app) ?? front())?.node("AXFocusedUIElement"),
                    try field.get("AXNumberOfCharacters") != nil, field.settable("AXSelectedText")
                {
                    // At a cursor the key gives its character, past any input method.
                    try await type(text, into: nil, replace: false, scope, input)
                    break
                }
                try strike(stroke, pid, input)
                try await arrive()
            case .scroll(let at, let right, let down):
                try await scroll(at, right: right, down: down, scope, input)
            case .choose(let from, let option):
                try await choose(option, from: try names.find(from, in: scope.number), input)
            case .answer(let accept, let text):
                try await answer(accept, text, scope, input)
            case .foreign(let name):
                throw Fail.unsupported(name)
            }
        } catch Fail.unknown(let why) {
            // A button that opens a dialog often answers only once the dialog is closed.
            // One that stood open before says nothing about this act.
            guard let now = openDialog(scope), Self.opened(now.node, before: before?.node) else {
                throw Fail.unknown(why)
            }
            return ActDone(dialog: now.told)
        } catch Fail.late {
            throw input.begun ? Fail.unknown("the app stopped answering") : Fail.late
        }
        return ActDone(dialog: openDialog(scope)?.told)
    }

    /// Asks again until it holds, for about two seconds. What has gone away needs no more waiting.
    static func settles(
        within limit: Duration = .seconds(2), on _: isolated (any Actor)? = #isolation,
        _ holds: () throws(Fail) -> Bool
    ) async throws -> Bool {
        let end = ContinuousClock.now + limit
        repeat {
            do throws(Fail) {
                if try holds() { return true }
            } catch {
                if error == .gone { return true }
                // The app may be busy with what it was just told.
                if error != .late { throw error }
            }
            try await Task.sleep(for: .milliseconds(25))
        } while ContinuousClock.now < end
        return false
    }

    /// Events take a moment to reach the app, and a question or a press through
    /// Accessibility could overtake them.
    private func arrive() async throws { try await Task.sleep(for: .milliseconds(50)) }

    struct Scope {
        /// Zero is the whole desktop.
        var number: Int
        var window: Node?
    }

    private func top(_ scope: Scope) throws(Fail) -> Node? {
        if let window = scope.window { return window }
        return try front()?.node("AXFocusedWindow")
    }

    private func openDialog(_ scope: Scope) -> (node: Node, told: RawDialog)? {
        try? top(scope).flatMap { try dialog(over: $0) }
    }

    /// Whether the dialog that is open now came up since `before`.
    static func opened(_ now: Node, before: Node?) -> Bool { now != before }

    // MARK: Bringing forward

    /// Puts the window and its app in front. With `keys` it also has to take the
    /// keys, which some panels never do though they can be clicked.
    func bringForward(_ window: Node, keys: Bool = true, _ input: Input) async throws {
        let app = Node.app(window.pid)
        if try window.truth("AXMinimized") { _ = try input.set("AXMinimized", kCFBooleanFalse, on: window) }
        if window.can("AXRaise") { try input.perform("AXRaise", on: window) }
        _ = try input.set("AXMain", kCFBooleanTrue, on: window)
        if try !app.truth("AXFrontmost") { _ = try input.set("AXFrontmost", kCFBooleanTrue, on: app) }
        for _ in 0..<40 {
            if try app.truth("AXFrontmost"), try !keys || takesKeys(window) { return }
            try await Task.sleep(for: .milliseconds(25))
        }
        throw Fail.refused("this window of \(name(window.pid)) does not come to the front")
    }

    /// Whether the keys of its app go to this window or to a sheet on it.
    private func takesKeys(_ window: Node) throws(Fail) -> Bool {
        // An app that names no window has no other one to send them to.
        guard let focused = try Node.app(window.pid).node("AXFocusedWindow") else { return true }
        if focused == window { return true }
        if try focused.node("AXParent") == window { return true }
        return try window.node("AXParent") == focused
    }

    /// The app that takes the keys. `nil` leaves it to the system, which then
    /// also hears its own shortcuts.
    private func keyboard(_ scope: Scope, _ input: Input) async throws -> pid_t? {
        guard let window = scope.window else { return nil }
        return try await keyboard(in: window, input)
    }

    private func keyboard(in window: Node, _ input: Input) async throws -> pid_t {
        if try !Node.app(window.pid).truth("AXFrontmost") || !takesKeys(window) {
            try await bringForward(window, input)
        }
        return window.pid
    }

    // MARK: Pointer

    private func click(_ at: Act.Target, _ button: Act.Button, _ count: Int, _ scope: Scope, _ input: Input)
        async throws
    {
        guard (1...3).contains(count) else { throw Fail.refused("a click has one to three parts") }
        if case .element(let name) = at {
            let node = try names.find(name, in: scope.number)
            if try node.get("AXEnabled") as? Bool == false { throw Fail.refused("the element is disabled") }
            // This needs no pointer and works behind other windows.
            if button == .left, count == 1, node.can("AXPress") {
                return try input.perform("AXPress", on: node)
            }
        }
        let point = try await reach(at, scope, input)
        let (down, up, which): (CGEventType, CGEventType, CGMouseButton) =
            switch button {
            case .left: (.leftMouseDown, .leftMouseUp, .left)
            case .middle: (.otherMouseDown, .otherMouseUp, .center)
            case .right: (.rightMouseDown, .rightMouseUp, .right)
            }
        try input.post([mouse(.mouseMoved, point, which)], to: nil)
        try await Task.sleep(for: .milliseconds(20))
        for nth in 1...count {
            let pair = [mouse(down, point, which), mouse(up, point, which)]
            for event in pair { event?.setIntegerValueField(.mouseEventClickState, value: Int64(nth)) }
            // The release leaves with the press, so no button ever stays down.
            try input.post(pair, to: nil)
            try await Task.sleep(for: .milliseconds(20))
        }
        try await arrive()
    }

    private func mouse(_ type: CGEventType, _ point: CGPoint, _ button: CGMouseButton) -> CGEvent? {
        CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: point, mouseButton: button)
    }

    private func scroll(_ at: Act.Target?, right: Double, down: Double, _ scope: Scope, _ input: Input) async throws {
        let middle: Act.Target
        if let at {
            middle = at
        } else {
            let frame = try scope.window.map { window throws(Fail) in try window.frame() } ?? nil
            let size = frame?.size ?? CGDisplayBounds(CGMainDisplayID()).size
            middle = .point(size.width / 2, size.height / 2)
        }
        let point = try await reach(middle, scope, input)
        try input.post([mouse(.mouseMoved, point, .left)], to: nil)
        try await Task.sleep(for: .milliseconds(20))
        let wheel = CGEvent(
            scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: pixels(-down), wheel2: pixels(-right),
            wheel3: 0)
        wheel?.location = point
        try input.post([wheel], to: nil)
        try await arrive()
    }

    private func pixels(_ value: Double) -> Int32 {
        Int32(exactly: value.rounded()) ?? (value < 0 ? .min : value > 0 ? .max : 0)
    }

    /// The point on the screen to put the pointer on, with nothing foreign above it.
    private func reach(_ at: Act.Target, _ scope: Scope, _ input: Input) async throws -> CGPoint {
        var target: Node?
        if case .element(let name) = at {
            let node = try names.find(name, in: scope.number)
            if node.can("AXScrollToVisible") { try input.perform("AXScrollToVisible", on: node) }
            target = node
        }
        let owner = try target.map { node throws(Fail) in try window(of: node) } ?? scope.window
        for attempt in 0..<2 {
            let point: CGPoint
            switch at {
            case .element:
                guard let frame = try target?.frame(), !frame.isEmpty else { throw Fail.hidden }
                point = CGPoint(x: frame.midX, y: frame.midY)
            case .point(let x, let y):
                guard x.isFinite, y.isFinite else { throw Fail.refused("this is no point") }
                let origin = try scope.window?.frame()?.origin ?? .zero
                point = CGPoint(x: origin.x + x, y: origin.y + y)
            }
            guard let owner else { return point }
            guard let over = try stranger(at: point, to: owner) else { return point }
            if attempt == 1 { throw Fail.covered(over) }
            try await bringForward(owner, keys: false, input)
            // The window server needs a moment to put it on top.
            try await Task.sleep(for: .milliseconds(150))
        }
        throw Fail.hidden
    }

    private func window(of node: Node) throws(Fail) -> Node? {
        if try node.text("AXRole") == "AXWindow" { return node }
        return try node.node("AXWindow")
    }

    /// What lies at this point, if it belongs to another window than `owner`.
    private func stranger(at point: CGPoint, to owner: Node) throws -> String? {
        var ref: AXUIElement?
        let answer = AXUIElementCopyElementAtPosition(
            AXUIElementCreateSystemWide(), Float(point.x), Float(point.y), &ref)
        guard answer == .success, let ref else { return "nothing of this window is there" }
        let hit = Node(ref: ref)
        if hit.pid == owner.pid {
            // Menus and the bar of menus belong to the app and to no window.
            guard let window = try window(of: hit), window != owner else { return nil }
            if try window.node("AXParent") == owner { return nil }
            return try window.text("AXTitle") ?? "another window"
        }
        return name(hit.pid)
    }

    // MARK: Keyboard

    private func strike(_ stroke: Keys.Stroke, _ pid: pid_t?, _ input: Input) throws(Fail) {
        let pair = [true, false].map { down in
            let event = CGEvent(keyboardEventSource: nil, virtualKey: stroke.code, keyDown: down)
            event?.flags = stroke.flags
            if let text = stroke.text { write(text, on: event) }
            return event
        }
        try input.post(pair, to: pid)
    }

    private func write(_ text: String, on event: CGEvent?) {
        let units = Array(text.utf16)
        event?.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
    }

    private func type(_ text: String, into: Node?, replace: Bool, _ scope: Scope, _ input: Input) async throws {
        // The cursor of an app is in the window in front, so this one goes there first.
        if into == nil, scope.window != nil { _ = try await keyboard(scope, input) }
        let app = scope.window.map { Node.app($0.pid) } ?? front()
        guard let field = try into ?? app?.node("AXFocusedUIElement") else {
            guard !replace else { throw Fail.refused("nothing has the focus") }
            return try await typeKeys(text, try await keyboard(scope, input), input)
        }
        if into != nil {
            if try field.get("AXEnabled") as? Bool == false { throw Fail.refused("the field is locked") }
            if scope.window == nil {
                // The next key of the whole desktop goes to the app in front, such as Enter after a password.
                _ = try await keyboard(for: field, scope, input)
            } else {
                try await focus(field, input)
            }
        }
        let length = try field.get("AXNumberOfCharacters") as? Int
        var placed = false
        if let length, replace || into != nil {
            var range = CFRange(location: replace ? 0 : length, length: replace ? length : 0)
            if let value = AXValueCreate(.cfRange, &range) {
                placed = try input.set("AXSelectedTextRange", value, on: field)
            }
        }
        // Without the selection the text would land beside what it should replace.
        if length != nil, placed || !replace, field.settable("AXSelectedText") {
            let before = try contents(field)
            // The text goes in as it is, whatever keyboard the person has chosen.
            if try input.set("AXSelectedText", text as CFString, on: field) {
                return try await arrived(text, in: field, since: before, replace: replace)
            }
        }
        let pid = try await keyboard(for: into, scope, input)
        if replace, !placed {
            guard let all = await Keys.stroke("a", with: [.meta]) else { throw Fail.unsupported("type") }
            try strike(all, pid, input)
            try await selected(length, in: field)
        }
        let before = try contents(field)
        // Plain typing goes wherever the cursor goes. A replacement is for this field alone.
        let target = replace ? field : into
        if replace, text.isEmpty {
            guard let delete = await Keys.stroke("Delete", with: []) else { throw Fail.unsupported("type") }
            try strike(delete, pid, input)
            try await arrive()
        } else {
            try await typeKeys(text, pid, in: target, input)
        }
        if target != nil { try await arrived(text, in: field, since: before, replace: replace) }
    }

    /// Waits until the field shows that it took the text, where it shows anything.
    private func arrived(_ text: String, in field: Node, since before: Contents, replace: Bool) async throws {
        if before == Contents(secret: before.secret) || (text.isEmpty && !replace) { return }
        // What a secret shows is not what it holds.
        let shown = before.secret ? nil : before.text
        if replace, shown == text { return }
        // All of the field was selected. With nothing selected there was nothing to take out.
        if text.isEmpty, before.length == 0 || (shown == nil && before.selected == 0) { return }
        // A field can go away once it is full, such as one for a code. It had the text by then.
        let taken = try await Self.settles { () throws(Fail) in
            let now = try contents(field)
            // A secret of the same length looks the same.
            return now != before || (replace && before.secret && now.length == text.utf16.count)
        }
        guard taken else { throw Fail.unknown("the field shows no sign of the text") }
    }

    /// The app that takes the keys meant for `field`, which has the cursor and
    /// is in front. A named field never leaves the choice to the system.
    private func keyboard(for field: Node?, _ scope: Scope, _ input: Input) async throws -> pid_t? {
        guard let field else { return try await keyboard(scope, input) }
        guard let window = try window(of: field) else { throw Fail.refused("the field is in no window") }
        let pid = try await keyboard(in: window, input)
        // Another field can get the cursor when a window comes forward.
        try await focus(field, input)
        return pid
    }

    /// Waits until all of the field is selected, where the field can tell.
    private func selected(_ length: Int?, in field: Node) async throws {
        guard try field.range("AXSelectedTextRange") != nil else {
            return try await Task.sleep(for: .milliseconds(50))
        }
        for _ in 0..<20 {
            let range = try field.range("AXSelectedTextRange")
            // A secret may hide its length. With all of it selected, nothing stands before the cursor.
            if let length { if range?.length == length { return } } else if range?.location == 0 { return }
            try await Task.sleep(for: .milliseconds(25))
        }
        throw Fail.refused("the field does not let its text be replaced")
    }

    private struct Contents: Equatable {
        var text: String?
        var length: Int?
        /// Where the cursor is, or what is selected. All that some secrets show.
        var start: Int?
        var selected: Int?
        var secret = false
    }

    private func contents(_ field: Node) throws(Fail) -> Contents {
        let cursor = try field.range("AXSelectedTextRange")
        return Contents(
            text: try field.text("AXValue"), length: try field.get("AXNumberOfCharacters") as? Int,
            start: cursor?.location, selected: cursor?.length,
            secret: try field.text("AXSubrole") == "AXSecureTextField")
    }

    /// Puts the cursor in a field and makes sure that it is there, so that no
    /// text ever lands in another one.
    private func focus(_ field: Node, _ input: Input) async throws {
        for attempt in 0..<2 {
            if try field.truth("AXFocused") { return }
            _ = try input.set("AXFocused", kCFBooleanTrue, on: field)
            for _ in 0..<20 {
                if try field.truth("AXFocused") { return }
                try await Task.sleep(for: .milliseconds(25))
            }
            if attempt == 0, let window = try window(of: field) { try await bringForward(window, input) }
        }
        throw Fail.refused("the field does not take the cursor")
    }

    /// With a field, nothing of the text ever lands in another one.
    private func typeKeys(_ text: String, _ pid: pid_t?, in field: Node? = nil, _ input: Input) async throws {
        var moved = false
        for piece in Keys.pieces(text) {
            // Tab and Enter can move the cursor on or send the form.
            if moved, let field {
                try await arrive()
                let now = try? Node.app(field.pid).node("AXFocusedUIElement")
                guard now == field || (try? field.truth("AXFocused")) == true else {
                    throw Fail.unknown("the cursor left the field before the end of the text")
                }
            }
            let named = ["\n": "Enter", "\t": "Tab"][piece]
            moved = named != nil
            let stroke =
                if let named { await Keys.stroke(named, with: []) } else {
                    Keys.Stroke(code: 0, flags: [], text: piece)
                }
            if let stroke { try strike(stroke, pid, input) }
            try await Task.sleep(for: .milliseconds(8))
        }
        try await arrive()
    }

    // MARK: Lists and dialogs

    private func choose(_ option: String, from list: Node, _ input: Input) async throws {
        let role = try list.text("AXRole")
        guard role == "AXPopUpButton" || role == "AXMenuButton" else {
            throw Fail.refused("this is not a list of options")
        }
        if try list.get("AXEnabled") as? Bool == false { throw Fail.refused("the list is locked") }
        var menu = try self.menu(of: list)
        if menu == nil {
            do {
                try input.perform("AXPress", on: list)
            } catch Fail.unknown {
                // The app is busy with the open menu. Whether it is there is asked next.
            }
            for _ in 0..<80 where menu == nil {
                try await Task.sleep(for: .milliseconds(25))
                menu = try self.menu(of: list)
            }
        }
        guard let menu else { throw Fail.unknown("no options have appeared") }
        let wanted = option.trimmingCharacters(in: .whitespaces)
        let before = try shown(list)
        var labels: [String] = []
        for item in try menu.nodes("AXChildren") {
            let label = (try item.text("AXTitle") ?? "").trimmingCharacters(in: .whitespaces)
            guard label == wanted else {
                if !label.isEmpty { labels.append(label) }
                continue
            }
            if try item.get("AXEnabled") as? Bool == false {
                try await close(menu, of: list, input)
                throw Fail.refused("the option is locked")
            }
            try input.perform("AXPress", on: item)
            // The menu answers at once, and the app has the choice only when it has closed.
            let taken = try await Self.settles { () throws(Fail) in
                guard try self.menu(of: list) == nil else { return false }
                let now = try shown(list)
                return now == nil || now == wanted || now != before
            }
            guard taken || (try? shown(list)) == wanted else { throw Fail.unknown("the list does not show the choice") }
            return
        }
        try await close(menu, of: list, input)
        throw Fail.refused("no such option. There are: \(labels.joined(separator: ", "))")
    }

    /// Closing counts as input too. The person may be in this menu by now.
    private func close(_ menu: Node, of list: Node, _ input: Input) async throws {
        try input.may()
        _ = menu.perform("AXCancel")
        // The next choice must not meet the old menu.
        _ = try await Self.settles { () throws(Fail) in try self.menu(of: list) == nil }
    }

    /// The choice that a list shows. A menu of commands shows none.
    private func shown(_ list: Node) throws(Fail) -> String? {
        guard try list.text("AXRole") == "AXPopUpButton" else { return nil }
        return try list.text("AXValue")?.trimmingCharacters(in: .whitespaces)
    }

    private func menu(of list: Node) throws(Fail) -> Node? {
        for holder in [list, Node.app(list.pid)] {
            for child in try holder.nodes("AXChildren") where try child.text("AXRole") == "AXMenu" { return child }
        }
        return nil
    }

    private func answer(_ accept: Bool, _ text: String?, _ scope: Scope, _ input: Input) async throws {
        guard let window = try top(scope), let (node, _) = try dialog(over: window) else {
            throw Fail.refused("no dialog is open")
        }
        guard let button = try node.node(accept ? "AXDefaultButton" : "AXCancelButton") else {
            throw Fail.refused("the dialog names no button for this. Click the one you mean")
        }
        if let text {
            var next = [node]
            var field: Node?
            while field == nil, let node = next.popLast() {
                if try node.text("AXRole") == "AXTextField" { field = node }
                next += try node.nodes("AXChildren").reversed()
            }
            guard let field else { throw Fail.refused("the dialog has no field for text") }
            try await type(text, into: field, replace: true, scope, input)
        }
        try input.perform("AXPress", on: button)
        // A sheet stays for a moment after its answer has arrived.
        _ = try await Self.settles { () throws(Fail) in try dialog(over: window)?.node != node }
    }
}
