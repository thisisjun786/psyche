// SPDX-License-Identifier: AGPL-3.0-only
// The smallest app around the library. A product signs its own.
import AppKit
import PsycheSurface

struct OneSignIn: CredentialSource {
    func credential(for place: String) async throws -> Credential? {
        place == "dev.psyche.test" ? Credential(account: "mara", secret: "open sesame") : nil
    }
}

let folder = URL(fileURLWithPath: CommandLine.arguments[1])
let host = Host(outbox: try Outbox(directory: folder), credentials: OneSignIn())
Task {
    await host.run()
    exit(0)
}
NSApplication.shared.setActivationPolicy(.prohibited)
NSApplication.shared.run()
