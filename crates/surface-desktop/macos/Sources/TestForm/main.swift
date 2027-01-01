// SPDX-License-Identifier: AGPL-3.0-only
// A form for the tests. It writes what reaches it into its own status line.
import AppKit

/// Takes its text from keys alone, as the editors of many apps do.
final class KeysOnly: NSTextView {
    @available(macOS, deprecated: 10.10, message: "The newer way does not reach what other apps are told.")
    override func accessibilityIsAttributeSettable(_ attribute: NSAccessibility.Attribute) -> Bool {
        attribute != .selectedText && super.accessibilityIsAttributeSettable(attribute)
    }
}

@MainActor
final class Form: NSObject, NSApplicationDelegate, NSTextFieldDelegate, NSTableViewDataSource {
    let window = NSWindow(
        contentRect: NSRect(x: 200, y: 200, width: 480, height: 560), styleMask: [.titled, .closable, .miniaturizable],
        backing: .buffered, defer: false)
    let second = NSWindow(
        contentRect: NSRect(x: 720, y: 200, width: 240, height: 120), styleMask: [.titled], backing: .buffered,
        defer: false)
    let status = NSTextField(labelWithString: "Nothing yet")
    let typed = NSTextField(labelWithString: "City changed 0 times")
    let city = NSTextField(string: "Seoul")
    let account = NSTextField(string: "")
    let secret = NSSecureTextField(string: "")
    let size = NSPopUpButton()
    let notes = NSTextView(frame: NSRect(x: 0, y: 0, width: 420, height: 60))
    let code = KeysOnly(frame: NSRect(x: 0, y: 0, width: 420, height: 30))
    let receipt = KeysOnly(frame: NSRect(x: 0, y: 0, width: 420, height: 30))
    var changes = 0

    func applicationDidFinishLaunching(_: Notification) {
        window.title = "Order"
        let menus = NSMenu()
        for (name, items) in [("TestForm", []), ("Edit", [("Select All", #selector(NSText.selectAll(_:)), "a")])] {
            let menu = NSMenu(title: name)
            for (title, action, key) in items { menu.addItem(withTitle: title, action: action, keyEquivalent: key) }
            menus.addItem(withTitle: name, action: nil, keyEquivalent: "").submenu = menu
        }
        NSApp.mainMenu = menus
        let gift = NSButton(checkboxWithTitle: "Gift", target: nil, action: nil)
        let send = NSButton(title: "Send", target: self, action: #selector(sendOrder))
        let locked = NSButton(title: "Locked", target: self, action: #selector(sendOrder))
        locked.isEnabled = false
        let ask = NSButton(title: "Cancel order", target: self, action: #selector(askBeside))
        let block = NSButton(title: "Ask first", target: self, action: #selector(askAndWait))
        let enter = NSButton(title: "Sign in", target: self, action: #selector(signIn))
        let another = NSButton(title: "Another window", target: self, action: #selector(openAnother))
        size.addItems(withTitles: ["Small", "Large"])
        size.setAccessibilityLabel("Size")
        city.setAccessibilityLabel("City")
        city.delegate = self
        account.setAccessibilityLabel("Account")
        secret.setAccessibilityLabel("Password")
        notes.setAccessibilityLabel("Notes")
        let paper = NSScrollView(frame: NSRect(x: 0, y: 0, width: 420, height: 60))
        paper.documentView = notes
        code.setAccessibilityLabel("Code")
        let board = NSScrollView(frame: NSRect(x: 0, y: 0, width: 420, height: 30))
        board.documentView = code
        receipt.setAccessibilityLabel("Receipt")
        receipt.string = "Paid"
        receipt.isEditable = false
        let paid = NSScrollView(frame: NSRect(x: 0, y: 0, width: 420, height: 30))
        paid.documentView = receipt
        let table = NSTableView()
        table.addTableColumn(NSTableColumn(identifier: .init("item")))
        table.dataSource = self
        let rows = NSScrollView()
        rows.documentView = table
        let stack = NSStackView(views: [
            status, typed, city, size, gift, send, locked, ask, block, another, account, secret, enter, paper, board, paid, rows,
        ])
        stack.orientation = .vertical
        for (view, height) in [(paper, 60.0), (board, 30.0), (paid, 30.0), (rows, 90.0)] {
            view.heightAnchor.constraint(equalToConstant: height).isActive = true
            view.widthAnchor.constraint(equalToConstant: 420).isActive = true
        }
        window.contentView = stack
        window.makeKeyAndOrderFront(nil)
        NSApp.activate()
        print("ready")
        fflush(stdout)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_: NSApplication) -> Bool { true }
    func numberOfRows(in _: NSTableView) -> Int { 500 }
    func tableView(_: NSTableView, objectValueFor _: NSTableColumn?, row: Int) -> Any? { "Item \(row)" }

    func controlTextDidChange(_: Notification) {
        changes += 1
        typed.stringValue = "City changed \(changes) times"
    }

    @objc func sendOrder() {
        status.stringValue = "Sent \(city.stringValue), \(size.titleOfSelectedItem ?? "")"
    }

    @objc func openAnother() {
        let other = NSTextField(string: "")
        other.setAccessibilityLabel("Other")
        second.title = "Another"
        second.contentView = other
        second.makeKeyAndOrderFront(nil)
        second.makeFirstResponder(other)
    }

    @objc func signIn() {
        status.stringValue = secret.stringValue == "open sesame" ? "Hello \(account.stringValue)" : "Wrong password"
    }

    func question() -> NSAlert {
        let alert = NSAlert()
        alert.messageText = "Really cancel?"
        alert.addButton(withTitle: "Yes")
        alert.addButton(withTitle: "Cancel")
        return alert
    }

    @objc func askBeside() {
        question().beginSheetModal(for: window) { [self] answer in
            status.stringValue = answer == .alertFirstButtonReturn ? "Cancelled" : "Kept"
        }
    }

    /// Stands still until somebody answers, as many older apps do.
    @objc func askAndWait() {
        status.stringValue = question().runModal() == .alertFirstButtonReturn ? "Cancelled" : "Kept"
    }
}

// Moves the pointer a little, as the person would.
if CommandLine.arguments.contains("--person") {
    let to = CGPoint(x: 40, y: 40)
    CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: to, mouseButton: .left)?
        .post(tap: .cghidEventTap)
    Thread.sleep(forTimeInterval: 0.2)
    exit(0)
}

let form = Form()
NSApplication.shared.setActivationPolicy(.regular)
NSApplication.shared.delegate = form
NSApplication.shared.run()
