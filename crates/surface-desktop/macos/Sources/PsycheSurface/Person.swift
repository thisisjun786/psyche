// SPDX-License-Identifier: AGPL-3.0-only
import CoreGraphics
import Foundation

/// Marks the input of this library, so that it never passes for the person's.
let ownInput: Int64 = 0x7073_7973

/// Notices that the person types, clicks, scrolls or moves the pointer. It
/// keeps only how often, never what.
final class Person: @unchecked Sendable {
    private struct State {
        var count: UInt64 = 0
        var last = ContinuousClock.now - .seconds(1)
        var watching = false
        var stopped = false
        /// The loop that hears the events, while it runs.
        var loop: CFRunLoop?
    }
    private let lock = NSLock()
    private var state = State()
    private let tell: @Sendable (UInt64) -> Void
    // Only the thread of the tap uses it.
    private var tap: CFMachPort?

    init(tell: @escaping @Sendable (UInt64) -> Void) {
        self.tell = tell
    }

    /// Grows each time the person takes over.
    var count: UInt64 { lock.withLock { state.count } }

    /// Starts to listen, once the person has allowed it.
    func watch() {
        guard Permissions.current.person,
            lock.withLock({
                guard !state.watching, !state.stopped else { return false }
                state.watching = true
                return true
            })
        else { return }
        let thread = Thread { [self] in listen() }
        thread.name = "psyche.person"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    /// Ends the listening for good. Without it the tap outlives its host.
    func stop() {
        let loop = lock.withLock {
            state.stopped = true
            return state.loop
        }
        guard let loop else { return }
        // A block also ends a loop that is only about to run.
        CFRunLoopPerformBlock(loop, CFRunLoopMode.defaultMode.rawValue) { CFRunLoopStop(loop) }
        CFRunLoopWakeUp(loop)
    }

    private func listen() {
        defer { lock.withLock { state.watching = false } }
        let kinds: [CGEventType] = [
            .keyDown, .flagsChanged, .leftMouseDown, .rightMouseDown, .otherMouseDown, .mouseMoved,
            .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .scrollWheel,
        ]
        let mask = kinds.reduce(CGEventMask(0)) { $0 | 1 << $1.rawValue }
        // The thread, and with it this object, lives as long as the tap.
        let me = Unmanaged.passUnretained(self).toOpaque()
        guard
            let tap = CGEvent.tapCreate(
                tap: .cgSessionEventTap, place: .headInsertEventTap, options: .listenOnly,
                eventsOfInterest: mask,
                callback: { _, type, event, me in
                    guard let me else { return nil }
                    Unmanaged<Person>.fromOpaque(me).takeUnretainedValue().heard(type, event)
                    return Unmanaged.passUnretained(event)
                }, userInfo: me)
        else { return }
        self.tap = tap
        CGEvent.tapEnable(tap: tap, enable: true)
        attend(to: tap)
        self.tap = nil
    }

    /// Hears what arrives at this port until `stop`, and closes it.
    func attend(to port: CFMachPort) {
        defer { CFMachPortInvalidate(port) }
        let source = CFMachPortCreateRunLoopSource(nil, port, 0)
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, .commonModes)
        let wanted = lock.withLock {
            if !state.stopped { state.loop = CFRunLoopGetCurrent() }
            return !state.stopped
        }
        if wanted { CFRunLoopRun() }
        lock.withLock { state.loop = nil }
    }

    private func heard(_ type: CGEventType, _ event: CGEvent) {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let tap { CGEvent.tapEnable(tap: tap, enable: true) }
            return
        }
        if event.getIntegerValueField(.eventSourceUserData) != ownInput { noticed() }
    }

    /// Counts at once, whatever came before.
    func tookOver() {
        let count = lock.withLock {
            state.last = .now
            state.count += 1
            return state.count
        }
        tell(count)
    }

    /// A moving pointer sends hundreds of events. One in 50 ms is enough.
    func noticed() {
        let count: UInt64? = lock.withLock {
            let now = ContinuousClock.now
            guard now - state.last >= .milliseconds(50) else { return nil }
            state.last = now
            state.count += 1
            return state.count
        }
        if let count { tell(count) }
    }
}
