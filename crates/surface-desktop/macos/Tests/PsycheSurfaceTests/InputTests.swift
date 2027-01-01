// SPDX-License-Identifier: AGPL-3.0-only
import ApplicationServices
import Foundation
import Testing

@testable import PsycheSurface

@Suite struct InputTests {
    @Test func nothingLeavesOnceThePersonHasTakenOver() throws {
        let person = Person { _ in }
        let input = Input(person, since: person.count)
        try input.may()
        person.noticed()
        #expect(throws: Fail.yielded(begun: true)) { try input.may() }
        // The asking side had not heard of it yet.
        #expect(throws: Fail.yielded(begun: false)) { try Input(person, since: 0).may() }
        try Input(person, since: person.count).may()
    }

    @Test func aStopEndsOneActAndNoOther() throws {
        let (person, stops) = (Person { _ in }, Stops())
        func input(_ act: UInt64) -> Input { Input(person, since: person.count) { stops.has(act) } }
        let (first, second) = (input(1), input(2))
        try first.may()
        stops.stop(1)
        #expect(throws: Fail.yielded(begun: true)) { try first.may() }
        try second.may()
        // A stop that comes too late leaves nothing behind.
        stops.ended(1)
        stops.stop(1)
        #expect(!stops.has(1))
    }

    @Test func aDialogThatWasOpenBeforeProvesNothing() {
        let (old, new) = (Node.app(1), Node.app(2))
        #expect(!Desktop.opened(old, before: old))
        #expect(Desktop.opened(new, before: old))
        #expect(Desktop.opened(new, before: nil))
    }

    @Test func aFieldThatGoesAwayAfterItsTextHasTakenIt() async throws {
        var answers: [Fail?] = [nil, .late, .gone]
        let taken = try await Desktop.settles { () throws(Fail) in
            if let fail = answers.removeFirst() { throw fail }
            return false
        }
        #expect(taken && answers.isEmpty)
        let never = try await Desktop.settles(within: .milliseconds(60)) { () throws(Fail) in false }
        #expect(!never)
    }

    @Test func aMovingPointerIsToldOnce() {
        let person = Person { _ in }
        for _ in 0..<100 { person.noticed() }
        #expect(person.count <= 3)
        #expect(person.count >= 1)
    }

    @Test func textIsCutBetweenCharactersOnly() {
        let family = "👨‍👩‍👧‍👦"
        let text = String(repeating: "가", count: 19) + family + "\n끝\t"
        let pieces = Keys.pieces(text)
        #expect(pieces.joined() == text)
        #expect(pieces == [String(repeating: "가", count: 19), family, "\n", "끝", "\t"])
        #expect(Keys.pieces("") == [])
    }

    @Test @MainActor func aKeyIsFoundByWhatItGives() throws {
        #expect(Keys.stroke("Enter", with: [])?.code == 36)
        #expect(Keys.stroke("Entr", with: []) == nil)
        #expect(Keys.stroke("", with: []) == nil)
        let small = try #require(Keys.stroke("s", with: [.meta]))
        let large = try #require(Keys.stroke("S", with: [.meta]))
        #expect(small == large)
        #expect(small.flags == .maskCommand)
        #expect(Keys.stroke("S", with: [])?.flags == .maskShift)
        // Only a shortcut leaves the character to the keyboard.
        #expect(Keys.stroke("z", with: [])?.text == "z")
        #expect(Keys.stroke("z", with: [.shift])?.text == "Z")
        #expect(Keys.stroke("1", with: [.shift])?.text == nil)
        #expect(small.text == nil && Keys.stroke("Enter", with: [])?.text == nil)
        let sign = try #require(Keys.stroke("}", with: []))
        #expect(Keys.stroke("}", with: [.meta])?.flags == sign.flags.union(.maskCommand))
        #expect(Keys.stroke("가", with: [])?.text == "가")
    }

    @Test func aNameIsGivenOnceAndEndsWithItsElement() throws {
        var names = Names()
        let (a, b) = (Node.app(1), Node.app(2))
        let first = names.name([a, b], in: 7)
        #expect(names.name([a, b], in: 7) == first)
        #expect(try names.find(first[0], in: 7) == a)
        #expect(throws: Fail.gone) { try names.find(first[0], in: 8) }
        _ = names.name([b], in: 7)
        #expect(throws: Fail.gone) { try names.find(first[0], in: 7) }
        #expect(names.name([a, b], in: 7)[0] != first[0])
        // Another run of the app knows none of these.
        var later = Names()
        _ = later.name([a, b], in: 7)
        #expect(throws: Fail.gone) { try later.find(first[1], in: 7) }
    }

    @Test func aWindowKeepsItsNumberWhileItsAppDoesNotAnswer() {
        var names = Names()
        let (hung, closed) = (Node.app(1), Node.app(2))
        let (first, second) = (names.window(hung), names.window(closed))
        names.keep([], and: [1])
        #expect(names.window(first) == hung)
        #expect(names.window(second) == nil)
    }

    @Test(.timeLimit(.minutes(1)), arguments: [false, true])
    func listeningEndsWithItsHost(stoppedFirst: Bool) async {
        let person = Person { _ in }
        if stoppedFirst { person.stop() }
        let valid = await withCheckedContinuation { done in
            Thread {
                let port = CFMachPortCreate(nil, { _, _, _, _ in }, nil, nil)!
                if !stoppedFirst {
                    // Runs once the loop hears the port.
                    CFRunLoopPerformBlock(CFRunLoopGetCurrent(), CFRunLoopMode.defaultMode.rawValue) {
                        Thread { person.stop() }.start()
                    }
                }
                person.attend(to: port)
                done.resume(returning: CFMachPortIsValid(port))
            }.start()
        }
        #expect(!valid)
    }

    @Test func aValueThatComesTooLateIsNotAMissingOne() throws {
        func failed(_ error: AXError) throws -> CFTypeRef {
            var error = error
            return try #require(AXValueCreate(.axError, &error))
        }
        let values = [try failed(.cannotComplete), try failed(.attributeUnsupported), "Order" as CFString, kCFNull!]
        let (found, late) = Node.sort(["AXChildren", "AXValue", "AXTitle", "AXURL"], values)
        #expect(late == ["AXChildren"])
        #expect(Array(found.keys) == ["AXTitle"])
    }

    @Test func anAppThatDoesNotAnswerIsNamedOnce() {
        var walk = Walk()
        walk.silent("Mail")
        walk.silent("Mail")
        #expect(walk.unread == ["Mail, which does not answer"])
    }

    @Test func actsAreReadAsTheOtherSideWritesThem() throws {
        func read(_ text: String) throws -> Act { try JSONDecoder().decode(Act.self, from: Data(text.utf8)) }
        guard case .click(.element("a.1.2"), .right, 2) = try read(
            #"{"act":"click","at":{"element":"a.1.2"},"button":"right","count":2}"#)
        else { return #expect(Bool(false), "click") }
        guard case .scroll(.point(3, 4), 0, 9) = try read(
            #"{"act":"scroll","at":{"point":{"x":3.0,"y":4.0}},"right":0.0,"down":9.0}"#)
        else { return #expect(Bool(false), "scroll") }
        guard case .foreign("navigate") = try read(#"{"act":"navigate","address":"https://example.com"}"#)
        else { return #expect(Bool(false), "navigate") }
    }
}
