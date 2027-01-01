// SPDX-License-Identifier: AGPL-3.0-only
import Foundation
import Testing

@testable import PsycheSurface

@Suite struct OutboxTests {
    private func folder() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("psyche-\(UUID().uuidString)")
    }

    private func mode(_ url: URL) throws -> Int? {
        try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int
    }

    @Test func aPictureWaitsUntilItIsTaken() throws {
        let outbox = try Outbox(directory: folder())
        defer { try? FileManager.default.removeItem(at: outbox.directory) }
        let first = try outbox.put(Data([1, 2]))
        let second = try outbox.put(Data([3]))
        #expect(first != second)
        #expect(try mode(outbox.directory) == 0o700)
        #expect(try mode(first) == 0o600)
        #expect(try outbox.take(first) == Data([1, 2]))
        #expect(try outbox.waiting().map(\.lastPathComponent) == [second.lastPathComponent])
        #expect(throws: (any Error).self) { try outbox.take(first) }
    }

    @Test func ageAloneRemovesNothing() throws {
        let place = folder()
        defer { try? FileManager.default.removeItem(at: place) }
        let old = try Outbox(directory: place).put(Data([1]))
        let longAgo = Date(timeIntervalSinceNow: -400 * 86_400)
        try FileManager.default.setAttributes([.modificationDate: longAgo], ofItemAtPath: old.path)
        // Opening the folder again and putting more into it leaves the old one alone.
        let outbox = try Outbox(directory: place)
        let new = try outbox.put(Data([2]))
        #expect(try outbox.waiting().count == 2)
        try outbox.clear(before: Date(timeIntervalSinceNow: -86_400))
        #expect(try outbox.waiting().map(\.lastPathComponent) == [new.lastPathComponent])
    }
}
