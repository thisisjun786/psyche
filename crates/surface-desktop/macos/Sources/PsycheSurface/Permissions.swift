// SPDX-License-Identifier: AGPL-3.0-only
import ApplicationServices

/// What macOS allows the app that uses this library. Asking the person for
/// more is up to the app.
public struct Permissions: Sendable, Codable, Equatable {
    /// Read and operate the windows of other apps.
    public var accessibility: Bool
    /// Take pictures of the screen.
    public var capture: Bool
    /// Notice when the person types or moves the pointer.
    public var person: Bool

    public static var current: Permissions {
        let accessibility = AXIsProcessTrusted()
        return Permissions(
            accessibility: accessibility,
            capture: CGPreflightScreenCaptureAccess(),
            person: accessibility || CGPreflightListenEventAccess())
    }
}
