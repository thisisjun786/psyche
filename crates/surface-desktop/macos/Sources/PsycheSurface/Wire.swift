// SPDX-License-Identifier: AGPL-3.0-only
// The words between this library and `psys-surface-desktop`, one JSON object per line.

/// Grows when an older side could no longer understand a newer one.
let wireVersion = 1

struct Request: Decodable {
    enum Ask: String, Decodable {
        case hello, windows, look, act, focus, credential
        /// Nothing more of an act may leave.
        case stop
    }
    var id: UInt64
    var ask: Ask
    /// Without it the whole desktop is meant.
    var window: Int?
    var picture: Bool?
    var act: Act?
    /// The last news of the person that the asking side has heard.
    var person: UInt64?
    var place: String?
    /// The act to stop, by the number of its request.
    var of: UInt64?
}

/// Only to answer a request that could not be read.
struct Numbered: Decodable {
    var id: UInt64
}

enum Act: Decodable {
    enum Target: Decodable {
        case element(String)
        case point(Double, Double)

        private struct Point: Decodable {
            var x: Double
            var y: Double
        }
        private enum Key: CodingKey { case element, point }

        init(from decoder: any Decoder) throws {
            let values = try decoder.container(keyedBy: Key.self)
            if let id = try values.decodeIfPresent(String.self, forKey: .element) {
                self = .element(id)
            } else {
                let point = try values.decode(Point.self, forKey: .point)
                self = .point(point.x, point.y)
            }
        }
    }
    enum Button: String, Decodable { case left, middle, right }
    enum Modifier: String, Decodable { case alt, control, meta, shift }

    case click(at: Target, button: Button, count: Int)
    case type(text: String, into: String?, replace: Bool)
    case press(key: String, with: [Modifier])
    case scroll(at: Target?, right: Double, down: Double)
    case choose(from: String, option: String)
    case answer(accept: Bool, text: String?)
    /// An act of a browser, such as `navigate`.
    case foreign(String)

    private enum Key: CodingKey {
        case act, at, button, count, text, into, replace, key, with, right, down, from, option, accept
    }

    init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: Key.self)
        switch try values.decode(String.self, forKey: .act) {
        case "click":
            self = .click(
                at: try values.decode(Target.self, forKey: .at),
                button: try values.decode(Button.self, forKey: .button),
                count: try values.decode(Int.self, forKey: .count))
        case "type":
            self = .type(
                text: try values.decode(String.self, forKey: .text),
                into: try values.decodeIfPresent(String.self, forKey: .into),
                replace: try values.decode(Bool.self, forKey: .replace))
        case "press":
            self = .press(
                key: try values.decode(String.self, forKey: .key),
                with: try values.decode([Modifier].self, forKey: .with))
        case "scroll":
            self = .scroll(
                at: try values.decodeIfPresent(Target.self, forKey: .at),
                right: try values.decode(Double.self, forKey: .right),
                down: try values.decode(Double.self, forKey: .down))
        case "choose":
            self = .choose(
                from: try values.decode(String.self, forKey: .from),
                option: try values.decode(String.self, forKey: .option))
        case "answer":
            self = .answer(
                accept: try values.decode(Bool.self, forKey: .accept),
                text: try values.decodeIfPresent(String.self, forKey: .text))
        case let other:
            self = .foreign(other)
        }
    }
}

struct Hello: Encodable {
    var version = wireVersion
    var permissions = Permissions.current
}

struct WindowInfo: Encodable {
    var id: Int
    /// The bundle identifier, or an empty text for a program without one.
    var app: String
    var app_name: String
    var pid: Int32
    var title: String
    var focused: Bool
    var minimized: Bool
}

/// One element as macOS tells it. What it means in the words of `psys-surface`
/// is worked out on the other side.
struct RawElement: Encodable {
    var id: String
    var depth: Int
    var role: String
    var subrole: String?
    var title: String?
    var description: String?
    /// The text of another element that labels this one.
    var label: String?
    var placeholder: String?
    var value: Value?
    var enabled: Bool?
    var focused: Bool?
    var selected: Bool?
    var expanded: Bool?
    var width: Double?
    var height: Double?
}

enum Value: Encodable {
    case text(String)
    case number(Double)
    case truth(Bool)

    func encode(to encoder: any Encoder) throws {
        var out = encoder.singleValueContainer()
        switch self {
        case .text(let text): try out.encode(text)
        // JSON has no word for these.
        case .number(let number) where !number.isFinite: try out.encodeNil()
        case .number(let number): try out.encode(number)
        case .truth(let truth): try out.encode(truth)
        }
    }
}

struct RawView: Encodable {
    var width: Double
    var height: Double
}

struct RawDialog: Encodable {
    var kind: String
    var message: String
}

struct RawLook: Encodable {
    var title = ""
    var address = ""
    var elements: [RawElement] = []
    /// Rows of lists that are outside the view.
    var scrolled = 0
    /// Parts that could not be read, in words.
    var unread: [String] = []
    var view: RawView?
    var dialog: RawDialog?
    /// A file in the outbox. The reader removes it.
    var picture: String?
}

struct ActDone: Encodable {
    var dialog: RawDialog?
}

/// Why something was not done, or not surely.
enum Fail: Error, Equatable {
    /// `begun` tells whether part of the input had already left.
    case yielded(begun: Bool)
    case gone, hidden, closed, late
    case covered(String)
    case refused(String)
    case unsupported(String)
    /// The input left and no answer came.
    case unknown(String)
}

struct RawFail: Encodable {
    var kind: String
    var message = ""
    var begun = false

    init(_ error: any Error) {
        guard let fail = error as? Fail else {
            (kind, message) = ("refused", "\(error)")
            return
        }
        switch fail {
        case .yielded(let begun): (kind, self.begun) = ("yielded", begun)
        case .gone: kind = "gone"
        case .hidden: kind = "hidden"
        case .closed: kind = "closed"
        case .late: kind = "late"
        case .covered(let by): (kind, message) = ("covered", by)
        case .refused(let why): (kind, message) = ("refused", why)
        case .unsupported(let what): (kind, message) = ("unsupported", what)
        case .unknown(let why): (kind, message) = ("unknown", why)
        }
    }
}

struct Success<Answer: Encodable>: Encodable {
    var id: UInt64
    var ok: Answer
}

struct Failure: Encodable {
    var id: UInt64
    var error: RawFail
}

struct PersonNews: Encodable {
    var event = "person"
    var count: UInt64
}
