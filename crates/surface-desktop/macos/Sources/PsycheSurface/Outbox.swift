// SPDX-License-Identifier: AGPL-3.0-only
import Foundation

/// A folder where pictures wait until somebody takes them.
///
/// Nothing in it ends on its own. Whoever takes a picture removes it, and the
/// product may clear what was left behind by a program that stopped midway.
public final class Outbox: Sendable {
    public let directory: URL

    /// Makes the folder if it is not there. Only this user can open it.
    public init(directory: URL) throws {
        self.directory = directory
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700])
    }

    /// Writes a file under a new name and returns once all of it is there.
    public func put(_ data: Data, type: String = "png") throws -> URL {
        let file = directory.appendingPathComponent("\(UUID().uuidString).\(type)")
        try data.write(to: file, options: .withoutOverwriting)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path)
        return file
    }

    /// Returns the contents and removes the file.
    public func take(_ file: URL) throws -> Data {
        let data = try Data(contentsOf: file)
        try FileManager.default.removeItem(at: file)
        return data
    }

    /// What is waiting, the oldest first.
    public func waiting() throws -> [URL] {
        let files = try FileManager.default.contentsOfDirectory(
            at: directory, includingPropertiesForKeys: [.contentModificationDateKey, .isRegularFileKey])
        return try files
            .map { ($0, try $0.resourceValues(forKeys: [.contentModificationDateKey, .isRegularFileKey])) }
            .filter { $0.1.isRegularFile == true }
            .sorted { ($0.1.contentModificationDate ?? .distantPast) < ($1.1.contentModificationDate ?? .distantPast) }
            .map(\.0)
    }

    /// Removes what was put here before `date`. Only the product calls this.
    public func clear(before date: Date) throws {
        for file in try waiting() {
            let put = try file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate
            if let put, put < date {
                try FileManager.default.removeItem(at: file)
            }
        }
    }
}
