// SPDX-License-Identifier: AGPL-3.0-only
import CoreGraphics
import Foundation
import ImageIO
@preconcurrency import ScreenCaptureKit
import UniformTypeIdentifiers

enum Picture {
    /// A window by itself, even where others cover it.
    static func window(pid: pid_t, title: String, frame: CGRect) async throws -> Data {
        let alike = try await content().windows.filter { window in
            window.owningApplication?.processID == pid && abs(window.frame.minX - frame.minX) < 2
                && abs(window.frame.minY - frame.minY) < 2 && abs(window.frame.width - frame.width) < 2
                && abs(window.frame.height - frame.height) < 2
        }
        let named = alike.filter { ($0.title ?? "") == title }
        let fitting = named.isEmpty ? alike : named
        guard let window = fitting.first else { throw Fail.unsupported("a picture of a window that is not in view") }
        // Nothing public tells them apart, and a wrong picture is worse than none.
        guard fitting.count == 1 else {
            throw Fail.unsupported("a picture of one of two windows with the same title and place")
        }
        return try await shoot(SCContentFilter(desktopIndependentWindow: window))
    }

    /// The main screen.
    static func screen() async throws -> Data {
        let main = CGMainDisplayID()
        guard let display = try await content().displays.first(where: { $0.displayID == main }) else {
            throw Fail.unsupported("a picture, since there is no screen")
        }
        return try await shoot(SCContentFilter(display: display, excludingWindows: []))
    }

    private static func content() async throws -> SCShareableContent {
        guard CGPreflightScreenCaptureAccess() else {
            throw Fail.unsupported("pictures, until the person allows Screen Recording")
        }
        return try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
    }

    private static func shoot(_ filter: SCContentFilter) async throws -> Data {
        let how = SCStreamConfiguration()
        let scale = CGFloat(filter.pointPixelScale)
        how.width = max(1, Int(filter.contentRect.width * scale))
        how.height = max(1, Int(filter.contentRect.height * scale))
        how.showsCursor = false
        how.ignoreShadowsSingleWindow = true
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: how)
        let data = NSMutableData()
        guard let file = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
            throw Fail.refused("the picture could not be written")
        }
        CGImageDestinationAddImage(file, image, nil)
        guard CGImageDestinationFinalize(file) else { throw Fail.refused("the picture could not be written") }
        return data as Data
    }
}
