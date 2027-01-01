// SPDX-License-Identifier: AGPL-3.0-only
import Foundation
import Testing

@testable import PsycheSurface

private struct Vault: CredentialSource {
    func credential(for place: String) async throws -> Credential? {
        place == "here" ? Credential(account: "mara", secret: "s") : nil
    }
}

@Suite struct HostTests {
    /// Sends these lines to a host and returns its answers by number.
    private func ask(_ lines: [String], vault: (any CredentialSource)? = nil) async throws -> [Int: [String: Any]] {
        let (requests, answers) = (Pipe(), Pipe())
        let place = FileManager.default.temporaryDirectory.appendingPathComponent("psyche-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: place) }
        let host = Host(
            input: requests.fileHandleForReading, output: answers.fileHandleForWriting,
            outbox: try Outbox(directory: place), credentials: vault)
        try requests.fileHandleForWriting.write(contentsOf: Data((lines.joined(separator: "\n") + "\n").utf8))
        try requests.fileHandleForWriting.close()
        await host.run()
        // An answer of the vault comes on its own time.
        try await Task.sleep(for: .milliseconds(200))
        try answers.fileHandleForWriting.close()
        let data = try answers.fileHandleForReading.readToEnd() ?? Data()
        var found: [Int: [String: Any]] = [:]
        for line in data.split(separator: 0x0A) {
            let answer = try #require(try JSONSerialization.jsonObject(with: Data(line)) as? [String: Any])
            if let id = answer["id"] as? Int { found[id] = answer }
        }
        return found
    }

    @Test func theFirstAnswerNamesTheVersionAndWhatIsAllowed() async throws {
        let hello = try #require(try await ask([#"{"id":1,"ask":"hello"}"#])[1]?["ok"] as? [String: Any])
        #expect(hello["version"] as? Int == 1)
        #expect((hello["permissions"] as? [String: Any])?.keys.sorted() == ["accessibility", "capture", "person"])
    }

    @Test func aRequestNobodyKnowsIsRefusedAndTheRestGoesOn() async throws {
        let answers = try await ask(["no JSON", #"{"id":1,"ask":"dance"}"#, #"{"id":2,"ask":"hello"}"#])
        #expect((answers[1]?["error"] as? [String: Any])?["kind"] as? String == "unsupported")
        #expect(answers[2]?["ok"] != nil)
    }

    @Test func aStopIsHeardAtOnce() async throws {
        let answers = try await ask([#"{"id":1,"ask":"stop","of":7}"#])
        #expect(answers[1]?["ok"] as? Bool == true)
    }

    @Test func onlyTheVaultOfTheProductGivesSignIns() async throws {
        let (here, there) = (
            #"{"id":1,"ask":"credential","place":"here"}"#, #"{"id":2,"ask":"credential","place":"there"}"#
        )
        let answers = try await ask([here, there], vault: Vault())
        #expect((answers[1]?["ok"] as? [String: Any])?["account"] as? String == "mara")
        #expect(answers[2]?["ok"] is NSNull)
        let without = try await ask([here])
        #expect((without[1]?["error"] as? [String: Any])?["kind"] as? String == "unsupported")
    }
}
