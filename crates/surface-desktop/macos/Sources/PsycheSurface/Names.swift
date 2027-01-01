// SPDX-License-Identifier: AGPL-3.0-only
import Darwin

/// Gives elements names that last from one look to the next. A name is never
/// given twice, and those of an earlier run of the app are refused.
struct Names {
    private let run = String(UInt32.random(in: .min ... .max), radix: 36)
    private var last = 0
    private var windows: [Node: Int] = [:]
    /// What the newest look at each window found. Zero is the whole desktop.
    private var seen: [Int: (numbers: [Node: Int], nodes: [Int: Node])] = [:]

    mutating func window(_ node: Node) -> Int {
        if let number = windows[node] { return number }
        last += 1
        windows[node] = last
        return last
    }

    func window(_ number: Int) -> Node? {
        windows.first { $0.value == number }?.key
    }

    /// Forgets the windows that are no longer there. Those of an app that did not
    /// answer may still be.
    mutating func keep(_ open: Set<Node>, and silent: Set<pid_t>) {
        for (node, number) in windows where !open.contains(node) && !silent.contains(node.pid) {
            windows[node] = nil
            seen[number] = nil
        }
    }

    /// Names everything that one look at `window` found and forgets the rest.
    mutating func name(_ nodes: [Node], in window: Int) -> [String] {
        let before = seen[window]?.numbers ?? [:]
        var now: (numbers: [Node: Int], nodes: [Int: Node]) = ([:], [:])
        let names = nodes.map { node in
            var number = before[node] ?? now.numbers[node]
            if number == nil {
                last += 1
                number = last
            }
            now.numbers[node] = number
            now.nodes[number!] = node
            return "\(run).\(window).\(number!)"
        }
        seen[window] = now
        return names
    }

    func find(_ name: String, in window: Int) throws(Fail) -> Node {
        let parts = name.split(separator: ".")
        guard parts.count == 3, parts[0] == run, Int(parts[1]) == window, let number = Int(parts[2]),
            let node = seen[window]?.nodes[number]
        else { throw .gone }
        return node
    }
}
