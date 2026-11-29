import AppKit
import Carbon.HIToolbox
import CoreGraphics

@MainActor
final class DictationShortcut {
    private static let key = CGKeyCode(kVK_ANSI_F)
    private static let doubleTapWindow = Duration.milliseconds(350)

    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var pending: (pid: pid_t, flags: CGEventFlags, deadline: ContinuousClock.Instant)?
    private var replay: Task<Void, Never>?
    private var held = false
    var isRecording: () -> Bool = { false }
    var onStart: () -> Void = {}
    var onStop: () -> Void = {}

    func enable() -> Bool {
        if let tap, CFMachPortIsValid(tap) { return true }
        guard CGPreflightPostEventAccess() else { return false }
        disable()
        let mask = (CGEventMask(1) << CGEventType.keyDown.rawValue) | (CGEventMask(1) << CGEventType.keyUp.rawValue)
        guard let tap = CGEvent.tapCreate(
            tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap,
            eventsOfInterest: mask, callback: { _, type, event, context in
                MainActor.assumeIsolated {
                    let shortcut = Unmanaged<DictationShortcut>.fromOpaque(context!).takeUnretainedValue()
                    return shortcut.handle(type, event) ? nil : Unmanaged.passUnretained(event)
                }
            }, userInfo: Unmanaged.passUnretained(self).toOpaque()),
            let source = CFMachPortCreateRunLoopSource(nil, tap, 0) else { return false }
        self.tap = tap
        self.source = source
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        return true
    }

    func disable() {
        replayFind()
        held = false
        if let source { CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes) }
        if let tap { CFMachPortInvalidate(tap) }
        source = nil
        tap = nil
    }

    private func handle(_ type: CGEventType, _ event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            held = false
            replayFind()
            if let tap { CGEvent.tapEnable(tap: tap, enable: true) }
            return false
        }

        let f = event.getIntegerValueField(.keyboardEventKeycode) == Int64(Self.key)
        if type == .keyUp {
            guard f, held else { return false }
            held = false
            return true
        }

        let modifiers: CGEventFlags = [.maskCommand, .maskAlternate, .maskControl, .maskShift]
        guard f, event.flags.intersection(modifiers) == .maskCommand else {
            if f, held { return true }
            replayFind()
            return false
        }
        if held { return true }
        guard event.getIntegerValueField(.keyboardEventAutorepeat) == 0,
              let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier else { return false }
        held = true
        if isRecording() {
            Task { onStop() }
        } else if let pending, pending.pid == pid, ContinuousClock.now <= pending.deadline {
            self.pending = nil
            replay?.cancel()
            replay = nil
            Task { onStart() }
        } else {
            replayFind()
            let deadline = ContinuousClock.now + Self.doubleTapWindow
            pending = (pid, event.flags, deadline)
            replay = Task {
                try? await Task.sleep(until: deadline)
                guard !Task.isCancelled else { return }
                replayFind()
            }
        }
        return true
    }

    private func replayFind() {
        replay?.cancel()
        replay = nil
        guard let pending else { return }
        self.pending = nil
        // Deliver the original Find gesture to the app that was active at the first tap.
        for down in [true, false] {
            let event = CGEvent(keyboardEventSource: nil, virtualKey: Self.key, keyDown: down)
            event?.flags = pending.flags
            event?.postToPid(pending.pid)
        }
    }
}
