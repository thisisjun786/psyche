// SPDX-License-Identifier: AGPL-3.0-only
import AppKit
import ApplicationServices

/// Walks from some elements down to everything below them.
struct Walk {
    private static let asked = [
        "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXTitleUIElement", "AXPlaceholderValue",
        "AXValue", "AXEnabled", "AXFocused", "AXSelected", "AXExpanded", "AXSize", "AXChildren",
    ]
    /// Without one of these, words or whole elements are missing.
    private static let telling: Set = [
        "AXRole", "AXTitle", "AXDescription", "AXTitleUIElement", "AXPlaceholderValue", "AXValue", "AXChildren",
    ]
    private(set) var nodes: [Node] = []
    private(set) var elements: [RawElement] = []
    private(set) var scrolled = 0
    private(set) var unread: [String] = []
    private var seen: Set<Node> = []

    /// Names an app once whose contents are missing.
    mutating func silent(_ app: String) {
        let what = "\(app), which does not answer"
        if !unread.contains(what) { unread.append(what) }
    }

    /// One app that stops answering ends its own part and not the whole look.
    mutating func add(_ roots: [Node], of app: String) {
        var next = roots.reversed().map { ($0, 0) }
        while let (node, depth) = next.popLast() {
            guard seen.insert(node).inserted else { continue }
            do {
                let (values, late) = try node.read(Self.asked)
                if !late.isDisjoint(with: Self.telling) { silent("a part of \(app)") }
                guard let role = string(values["AXRole"]) else { continue }
                let element = raw(role, depth, values)
                // Columns show the cells of the rows once more.
                if role == "AXColumn" { continue }
                nodes.append(node)
                elements.append(element)
                next += try below(node, role, values).reversed().map { ($0, depth + 1) }
            } catch Fail.gone {
                // It went away during the look, so it is not on the screen.
            } catch {
                silent(app)
                return
            }
        }
    }

    private mutating func below(_ node: Node, _ role: String, _ values: [String: CFTypeRef]) throws(Fail) -> [Node] {
        switch role {
        case "AXMenuBarItem", "AXMenuItem":
            // Menus are there even while they are closed.
            if values["AXSelected"] as? Bool != true { return [] }
        case "AXTable", "AXOutline", "AXList":
            let (all, shown) = role == "AXList" ? ("AXChildren", "AXVisibleChildren") : ("AXRows", "AXVisibleRows")
            let visible = try node.nodes(shown)
            if !visible.isEmpty {
                scrolled += max(0, node.count(all) - visible.count)
                let header = role == "AXList" ? nil : try node.node("AXHeader")
                return (header.map { [$0] } ?? []) + visible
            }
        default: break
        }
        return list(values["AXChildren"])
    }

    private func raw(_ role: String, _ depth: Int, _ values: [String: CFTypeRef]) -> RawElement {
        let label = Node(values["AXTitleUIElement"])
        let size = size(values["AXSize"])
        return RawElement(
            id: "", depth: depth, role: role, subrole: string(values["AXSubrole"]),
            title: string(values["AXTitle"]), description: string(values["AXDescription"]),
            label: label.flatMap(spoken), placeholder: string(values["AXPlaceholderValue"]),
            value: value(values["AXValue"]), enabled: values["AXEnabled"] as? Bool,
            focused: values["AXFocused"] as? Bool, selected: values["AXSelected"] as? Bool,
            expanded: values["AXExpanded"] as? Bool, width: size.map { Double($0.width) },
            height: size.map { Double($0.height) })
    }
}

/// The text that an element shows or is called by.
func spoken(_ node: Node) -> String? {
    for name in ["AXValue", "AXTitle", "AXDescription"] {
        if let text = try? node.text(name), !text.isEmpty { return text }
    }
    return nil
}

private func value(_ value: CFTypeRef?) -> Value? {
    guard let value else { return nil }
    if let text = string(value) { return .text(text) }
    if CFGetTypeID(value) == CFBooleanGetTypeID() { return .truth(value as? Bool == true) }
    if let number = value as? NSNumber { return .number(number.doubleValue) }
    if let date = value as? Date { return .text(date.ISO8601Format()) }
    // A group of radio buttons or tabs names the chosen one.
    return Node(value).flatMap(spoken).map(Value.text)
}

/// The dialog that holds up a window, with the element that stands for it.
func dialog(over window: Node) throws(Fail) -> (node: Node, told: RawDialog)? {
    var found: (Node, String)?
    for child in try window.nodes("AXChildren") where try child.text("AXRole") == "AXSheet" {
        found = (child, "sheet")
    }
    if found == nil {
        let subrole = try window.text("AXSubrole")
        if try window.truth("AXModal") || subrole == "AXDialog" || subrole == "AXSystemDialog" {
            found = (window, "dialog")
        }
    }
    guard let (node, kind) = found else { return nil }
    var words: [String] = []
    var next = [node]
    while let node = next.popLast(), words.count < 20 {
        if try node.text("AXRole") == "AXStaticText" {
            if let text = spoken(node) { words.append(text) }
        } else {
            next += try node.nodes("AXChildren").reversed()
        }
    }
    return (node, RawDialog(kind: kind, message: words.joined(separator: "\n")))
}
