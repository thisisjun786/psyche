// SPDX-License-Identifier: AGPL-3.0-only
import Foundation

/// Lets Psyche see and operate this Mac through the app that runs it.
///
/// The app is signed by the product and holds what the person allowed. It
/// connects the host to `psys-surface-desktop` over standard input and output,
/// or over any other pair of files such as a socket.
public final class Host: Sendable {
    private let input: FileHandle
    private let line: Line
    private let desktop: Desktop
    private let person: Person
    private let stops = Stops()
    private let credentials: (any CredentialSource)?

    public init(
        input: FileHandle = .standardInput, output: FileHandle = .standardOutput, outbox: Outbox,
        credentials: (any CredentialSource)? = nil
    ) {
        let line = Line(output)
        self.input = input
        self.line = line
        self.credentials = credentials
        person = Person { line.send(PersonNews(count: $0)) }
        desktop = Desktop(outbox: outbox, person: person, stops: stops)
    }

    /// Answers until the other side closes the connection. The main run loop
    /// of the app has to run meanwhile.
    public func run() async {
        // One at a time and in order, since there is one keyboard. A vault may
        // wait for the person, so it holds nobody up.
        let (requests, queue) = AsyncStream.makeStream(of: Request.self)
        let worker = Task { [line, desktop] in
            for await request in requests {
                await Self.answer(request, on: line) { try await desktop.answer(request) }
            }
        }
        for await data in Self.lines(of: input) {
            let request: Request
            do {
                request = try JSONDecoder().decode(Request.self, from: data)
            } catch {
                if let id = try? JSONDecoder().decode(Numbered.self, from: data).id {
                    line.send(Failure(id: id, error: RawFail(Fail.unsupported("this request"))))
                }
                continue
            }
            if request.ask == .stop {
                // It must not wait for the act that it stops.
                if let act = request.of { stops.stop(act) }
                line.send(Success(id: request.id, ok: true))
            } else if request.ask == .credential {
                Task { [line, credentials] in
                    await Self.answer(request, on: line) {
                        guard let credentials else { throw Fail.unsupported("credentials") }
                        return try await credentials.credential(for: request.place ?? "")
                    }
                }
            } else {
                queue.yield(request)
            }
        }
        queue.finish()
        // What was asked before is still done, and nobody hears about it.
        await worker.value
        person.stop()
    }

    /// Splits at line feeds only. Text inside a request may hold other line separators.
    private static func lines(of input: FileHandle) -> AsyncStream<Data> {
        AsyncStream { lines in
            let thread = Thread {
                var rest = Data()
                var piece = [UInt8](repeating: 0, count: 1 << 16)
                // `FileHandle` would wait until the whole piece is full.
                while true {
                    let count = read(input.fileDescriptor, &piece, piece.count)
                    if count < 0, errno == EINTR { continue }
                    guard count > 0 else { break }
                    rest.append(contentsOf: piece[..<count])
                    while let end = rest.firstIndex(of: 0x0A) {
                        lines.yield(Data(rest[..<end]))
                        rest = Data(rest[(end + 1)...])
                    }
                }
                lines.finish()
            }
            thread.name = "psyche.requests"
            thread.start()
        }
    }

    private static func answer(
        _ request: Request, on line: Line, with work: () async throws -> (any Encodable & Sendable)?
    ) async {
        do {
            if let answer = try await work() {
                line.send(answer, for: request.id)
            } else {
                line.send(Success(id: request.id, ok: String?.none))
            }
        } catch {
            line.send(Failure(id: request.id, error: RawFail(error)))
        }
    }
}

/// Writes whole lines, whoever sends them.
final class Line: @unchecked Sendable {
    private let output: FileHandle
    private let lock = NSLock()

    init(_ output: FileHandle) {
        self.output = output
        // A reader that has left must not end the app.
        _ = fcntl(output.fileDescriptor, F_SETNOSIGPIPE, 1)
    }

    func send(_ answer: some Encodable, for id: UInt64) {
        send(Success(id: id, ok: answer))
    }

    func send(_ message: some Encodable) {
        guard var data = try? JSONEncoder().encode(message) else { return }
        data.append(0x0A)
        lock.withLock { try? output.write(contentsOf: data) }
    }
}
