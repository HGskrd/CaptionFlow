import AppKit
import ApplicationServices
import Carbon.HIToolbox

@MainActor
struct DictationTarget {
    let element: AXUIElement
    let pid: pid_t
    let webEditor: Bool

    static func focused(in expectedPID: pid_t? = nil) -> Self? {
        guard let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier,
              expectedPID == nil || expectedPID == pid else { return nil }
        let app = AXUIElementCreateApplication(pid)
        let system = AXUIElementCreateSystemWide()
        for scope in [app, system] {
            AXUIElementSetMessagingTimeout(scope, 0.3)
            guard let leaf = axElement(attribute(kAXFocusedUIElementAttribute, in: scope)) else { continue }
            let ancestor = axElement(attribute(kAXEditableAncestorAttribute, in: leaf))
            guard attribute(kAXSubroleAttribute, in: leaf) as? String != kAXSecureTextFieldSubrole else { return nil }
            for element in [ancestor, leaf].compactMap({ $0 }) {
                if let target = textTarget(element, in: pid, webEditor: ancestor != nil) { return target }
            }
        }
        return nil
    }

    static func enableWebAccessibility(in pid: pid_t) -> Bool {
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 0.3)
        // Electron exposes this switch to third-party accessibility clients.
        return AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue) == .success
    }

    private static func textTarget(_ element: AXUIElement, in expectedPID: pid_t, webEditor: Bool) -> Self? {
        var pid: pid_t = 0
        guard AXUIElementGetPid(element, &pid) == .success, pid == expectedPID,
              attribute(kAXSubroleAttribute, in: element) as? String != kAXSecureTextFieldSubrole,
              attribute(kAXEnabledAttribute, in: element) as? Bool != false,
              let role = attribute(kAXRoleAttribute, in: element) as? String else { return nil }
        let hasSelection = attribute(kAXSelectedTextRangeAttribute, in: element) != nil
        let canEdit = webEditor || isSettable(kAXSelectedTextAttribute, in: element)
            || isSettable(kAXValueAttribute, in: element)
        guard canEdit, role == kAXTextFieldRole || role == kAXTextAreaRole || hasSelection else { return nil }
        return Self(element: element, pid: pid, webEditor: webEditor)
    }

    private static func axElement(_ value: CFTypeRef?) -> AXUIElement? {
        guard let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return unsafeDowncast(value, to: AXUIElement.self)
    }

    var screen: NSScreen? {
        guard let value = Self.attribute(kAXPositionAttribute, in: element),
              CFGetTypeID(value) == AXValueGetTypeID(),
              let top = NSScreen.screens.first?.frame.maxY else { return nil }
        var point = CGPoint.zero
        guard AXValueGetValue(unsafeDowncast(value, to: AXValue.self), .cgPoint, &point) else { return nil }
        return NSScreen.screens.first { $0.frame.contains(CGPoint(x: point.x, y: top - point.y)) }
    }

    func insert(_ text: String) -> Bool {
        guard stillFocused else { return false }
        // Web editors update their draft and undo history through the app's paste event.
        if !webEditor, Self.isSettable(kAXSelectedTextAttribute, in: element),
           AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute as CFString, text as CFString) == .success {
            return true
        }
        return paste(text)
    }

    private var stillFocused: Bool {
        guard let target = Self.focused(in: pid) else { return false }
        return CFEqual(element, target.element)
    }

    private func paste(_ text: String) -> Bool {
        guard CGPreflightPostEventAccess(),
              let down = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_ANSI_V), keyDown: true),
              let up = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_ANSI_V), keyDown: false) else { return false }
        let clipboard = NSPasteboard.general
        let previousCount = clipboard.changeCount
        let previous = (clipboard.pasteboardItems ?? []).map { item in
            let copy = NSPasteboardItem()
            for type in item.types {
                if let data = item.data(forType: type) { copy.setData(data, forType: type) }
            }
            return copy
        }
        guard clipboard.changeCount == previousCount, stillFocused else { return false }
        clipboard.clearContents()
        let installed = clipboard.setString(text, forType: .string)
        let temporaryCount = clipboard.changeCount
        func restore() {
            guard clipboard.changeCount == temporaryCount else { return }
            clipboard.clearContents()
            if !previous.isEmpty { clipboard.writeObjects(previous) }
        }
        guard installed else { restore(); return false }
        down.flags = .maskCommand
        up.flags = .maskCommand
        down.post(tap: .cghidEventTap)
        up.post(tap: .cghidEventTap)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) { restore() }
        return true
    }

    private static func attribute(_ key: String, in element: AXUIElement) -> CFTypeRef? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, key as CFString, &value) == .success else { return nil }
        return value
    }

    private static func isSettable(_ key: String, in element: AXUIElement) -> Bool {
        var settable: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(element, key as CFString, &settable) == .success && settable.boolValue
    }
}
