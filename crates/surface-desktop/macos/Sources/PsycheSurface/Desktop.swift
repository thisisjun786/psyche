// SPDX-License-Identifier: AGPL-3.0-only
import AppKit
import ApplicationServices

/// The windows of this Mac: reads them here and operates them in `Operate.swift`.
///
/// Questions to other apps block, so the actor has a queue of its own.
actor Desktop {
    private let queue = DispatchSerialQueue(label: "psyche.desktop")
    nonisolated var unownedExecutor: UnownedSerialExecutor { queue.asUnownedSerialExecutor() }

    private let outbox: Outbox
    let person: Person
    private let stops: Stops
    var names = Names()
    /// Apps that were asked to show what they otherwise hide from Accessibility.
    private var opened: Set<pid_t> = []

    init(outbox: Outbox, person: Person, stops: Stops) {
        self.outbox = outbox
        self.person = person
        self.stops = stops
        // An app that hangs holds up one question for this long. It counts for this whole process.
        AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 3)
    }

    func answer(_ request: Request) async throws -> any Encodable & Sendable {
        person.watch()
        defer { stops.ended(request.id) }
        let input = Input(person, since: request.person ?? person.count) { [stops] in stops.has(request.id) }
        switch request.ask {
        case .hello:
            return Hello()
        case .windows:
            return try windows().found.map(\.info)
        case .look:
            return try await look(at: request.window, picture: request.picture == true)
        case .act:
            guard let act = request.act else { throw Fail.refused("no act was named") }
            return try await operate(act, in: request.window, input)
        case .focus:
            guard let window = request.window else { throw Fail.refused("no window was named") }
            try await bringForward(try open(window), input)
            return ActDone()
        case .credential, .stop:
            throw Fail.unsupported("this request here")
        }
    }

    // MARK: Windows

    struct Window {
        var node: Node
        var info: WindowInfo
    }

    /// The windows of every app, those in front first, and the apps that did not
    /// say which windows they have.
    func windows() throws -> (found: [Window], silent: [pid_t]) {
        guard AXIsProcessTrusted() else { throw notAllowed }
        var order: [pid_t] = []
        let shown = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        for window in shown as? [[String: Any]] ?? [] where window[kCGWindowLayer as String] as? Int == 0 {
            if let pid = window[kCGWindowOwnerPID as String] as? pid_t, !order.contains(pid) { order.append(pid) }
        }
        for app in NSWorkspace.shared.runningApplications
        where app.activationPolicy == .regular && !order.contains(app.processIdentifier) {
            order.append(app.processIdentifier)
        }
        var found: [Window] = []
        var open: Set<Node> = []
        var silent: [pid_t] = []
        for pid in order {
            let app = NSRunningApplication(processIdentifier: pid)
            let node = Node.app(pid)
            let values: [String: CFTypeRef]
            do throws(Fail) {
                values = try node.get(["AXWindows", "AXFocusedWindow", "AXFrontmost"])
            } catch {
                if error != .gone { silent.append(pid) }
                continue
            }
            let front = values["AXFrontmost"] as? Bool == true
            let focused = Node(values["AXFocusedWindow"])
            // The desktop itself is a window of the Finder without this role.
            for window in list(values["AXWindows"]) {
                do throws(Fail) {
                    guard try window.text("AXRole") == "AXWindow" else { continue }
                } catch {
                    if error == .gone { continue }
                    silent.append(pid)
                    break
                }
                guard open.insert(window).inserted else { continue }
                let info = WindowInfo(
                    id: names.window(window), app: app?.bundleIdentifier ?? "", app_name: app?.localizedName ?? "",
                    pid: pid, title: (try? window.text("AXTitle")) ?? "", focused: front && window == focused,
                    minimized: (try? window.truth("AXMinimized")) == true)
                found.append(Window(node: window, info: info))
            }
        }
        names.keep(open, and: Set(silent))
        return (found, silent)
    }

    /// A window that is still there.
    func open(_ number: Int) throws(Fail) -> Node {
        guard AXIsProcessTrusted() else { throw notAllowed }
        guard let window = names.window(number) else { throw .closed }
        do throws(Fail) {
            guard try window.text("AXRole") != nil else { throw .gone }
            return window
        } catch {
            throw error == .gone ? .closed : error
        }
    }

    /// The app in front, as Accessibility knows it.
    func front() -> Node? {
        NSWorkspace.shared.frontmostApplication.map { Node.app($0.processIdentifier) }
    }

    // MARK: Looking

    private func look(at number: Int?, picture: Bool) async throws -> RawLook {
        var look = RawLook()
        var walk = Walk()
        if let number {
            let window = try open(number)
            try await openUp(window.pid)
            look.title = try window.text("AXTitle") ?? ""
            look.address = try address(of: window)
            walk.add([window], of: name(window.pid))
            walk.add(menus(of: window.pid), of: name(window.pid))
            look.dialog = try? dialog(over: window)?.told
            let frame = try window.frame()
            look.view = frame.map { RawView(width: $0.width, height: $0.height) }
            if picture {
                await take(into: &look) { try await shoot(window) }
            }
        } else {
            let all = try windows()
            for pid in all.silent { walk.silent(name(pid)) }
            for window in all.found where !window.info.minimized {
                try await openUp(window.info.pid)
                walk.add([window.node], of: window.info.app_name)
            }
            if let front = front() {
                walk.add(menus(of: front.pid), of: name(front.pid))
                look.dialog = try? front.node("AXFocusedWindow").flatMap { try dialog(over: $0) }?.told
            }
            let main = CGDisplayBounds(CGMainDisplayID())
            look.view = RawView(width: main.width, height: main.height)
            if picture {
                await take(into: &look) { try await Picture.screen() }
                if NSScreen.screens.count > 1 { look.unread.append("a picture of the other screens") }
            }
        }
        look.elements = walk.elements
        for (at, name) in names.name(walk.nodes, in: number ?? 0).enumerated() { look.elements[at].id = name }
        look.scrolled = walk.scrolled
        look.unread += walk.unread
        return look
    }

    /// A picture that cannot be had is named and spoils nothing else.
    private func take(into look: inout RawLook, _ shoot: () async throws -> Data) async {
        do {
            look.picture = try outbox.put(try await shoot()).path
        } catch Fail.unsupported(let what), Fail.refused(let what) {
            look.unread.append(what)
        } catch {
            look.unread.append("a picture: \(error.localizedDescription)")
        }
    }

    /// A window that has just opened is told before it is in view, and it may
    /// still change its size.
    private func shoot(_ window: Node) async throws -> Data {
        let end = ContinuousClock.now + .seconds(2)
        while true {
            guard let frame = try window.frame() else {
                throw Fail.unsupported("a picture of a window without a place")
            }
            let title = try window.text("AXTitle") ?? ""
            if let picture = try await Picture.window(pid: window.pid, title: title, frame: frame) { return picture }
            guard try !window.truth("AXMinimized"), ContinuousClock.now < end else {
                throw Fail.unsupported("a picture of a window that is not in view")
            }
            try await Task.sleep(for: .milliseconds(50))
        }
    }

    /// The bar of menus, and menus that stand open beside the window.
    private func menus(of pid: pid_t) -> [Node] {
        let app = Node.app(pid)
        let bar = try? app.node("AXMenuBar")
        let loose = (try? app.nodes("AXChildren"))?.filter { (try? $0.text("AXRole")) == "AXMenu" } ?? []
        return (bar.map { [$0] } ?? []) + loose
    }

    /// The page or the file in this window.
    private func address(of window: Node) throws(Fail) -> String {
        if let file = try window.text("AXDocument"), !file.isEmpty { return file }
        // A browser keeps the page a few steps below the window.
        var row = [window]
        for _ in 0..<12 where !row.isEmpty {
            var below: [Node] = []
            for node in row {
                guard let values = try? node.get(["AXRole", "AXURL", "AXChildren"]) else { continue }
                if string(values["AXRole"]) == "AXWebArea" { return string(values["AXURL"]) ?? "" }
                below += list(values["AXChildren"])
            }
            // Past this it is no browser, and the search costs more than it finds.
            if below.count > 200 { break }
            row = below
        }
        return ""
    }

    /// Apps built on Electron show their page only when asked.
    private func openUp(_ pid: pid_t) async throws {
        guard opened.insert(pid).inserted else { return }
        if Node.app(pid).set("AXManualAccessibility", kCFBooleanTrue) == .success {
            try await Task.sleep(for: .milliseconds(500))
        }
    }

    func name(_ pid: pid_t) -> String {
        NSRunningApplication(processIdentifier: pid)?.localizedName ?? "an app"
    }
}
