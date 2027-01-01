// SPDX-License-Identifier: AGPL-3.0-only

/// What a sign-in form asks for.
public struct Credential: Sendable, Codable, CustomStringConvertible {
    public var account: String
    public var secret: String

    public init(account: String, secret: String) {
        self.account = account
        self.secret = secret
    }

    public var description: String { "Credential(\(account))" }
}

/// The vault of the product, such as its keychain. Psyche asks it and keeps nothing.
public protocol CredentialSource: Sendable {
    /// `place` is the address of a page or the bundle identifier of an app.
    /// Return `nil` when nothing is kept for it. This may wait for the person.
    func credential(for place: String) async throws -> Credential?
}
