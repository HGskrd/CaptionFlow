import AppKit

@MainActor
final class DictationOverlay {
    private final class Panel: NSPanel {
        override var canBecomeKey: Bool { false }
        override var canBecomeMain: Bool { false }
    }

    private let panel: NSPanel
    private let indicator: NSImageView
    private let label: NSTextField
    private let waveform: Waveform
    private var dismissal: Task<Void, Never>?

    init() {
        panel = Panel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                      backing: .buffered, defer: true)
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.animationBehavior = .utilityWindow

        let material = NSVisualEffectView()
        material.material = .hudWindow
        material.blendingMode = .behindWindow
        material.state = .active
        material.wantsLayer = true
        material.layer?.cornerRadius = 21
        material.layer?.masksToBounds = true

        indicator = NSImageView()
        indicator.contentTintColor = .systemRed
        label = NSTextField(labelWithString: "")
        label.font = .systemFont(ofSize: 13, weight: .semibold)
        label.textColor = .labelColor
        waveform = Waveform(frame: .zero)
        waveform.widthAnchor.constraint(equalToConstant: 40).isActive = true
        waveform.heightAnchor.constraint(equalToConstant: 20).isActive = true
        let content = NSStackView(views: [indicator, label, waveform])
        content.orientation = .horizontal
        content.alignment = .centerY
        content.spacing = 10
        content.translatesAutoresizingMaskIntoConstraints = false
        material.addSubview(content)
        NSLayoutConstraint.activate([
            content.leadingAnchor.constraint(equalTo: material.leadingAnchor, constant: 15),
            content.trailingAnchor.constraint(equalTo: material.trailingAnchor, constant: -15),
            content.centerYAnchor.constraint(equalTo: material.centerYAnchor),
        ])
        panel.contentView = material
    }

    func show(_ message: String, screen: NSScreen?, recording: Bool = false, dismiss: Bool = false) {
        dismissal?.cancel()
        let symbol = recording ? "mic.fill" : "waveform"
        indicator.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        indicator.contentTintColor = recording ? .systemRed : .secondaryLabelColor
        label.stringValue = message
        waveform.isHidden = !recording
        waveform.level = 0
        guard let screen = screen ?? NSScreen.screens.first(where: { $0.frame.contains(NSEvent.mouseLocation) }) ?? NSScreen.main else { return }
        let frame = screen.visibleFrame
        let width = indicator.fittingSize.width + label.intrinsicContentSize.width + (recording ? 92 : 48)
        panel.setFrame(NSRect(x: frame.midX - width / 2, y: frame.minY + 34, width: width, height: 42), display: true)
        panel.orderFrontRegardless()
        if dismiss {
            dismissal = Task {
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled else { return }
                panel.orderOut(nil)
            }
        }
    }

    func update(level: Float) { waveform.level = level }
    func hide() {
        dismissal?.cancel()
        panel.orderOut(nil)
    }

    private final class Waveform: NSView {
        private var levels = Array(repeating: CGFloat.zero, count: 7)
        var level: Float = 0 {
            didSet {
                let decibels = 20 * log10(max(0.0001, level))
                let height = CGFloat(min(1, max(0, (decibels + 48) / 35)))
                levels.removeFirst()
                levels.append(height)
                needsDisplay = true
            }
        }
        override func draw(_ dirtyRect: NSRect) {
            NSColor.labelColor.withAlphaComponent(0.78).setFill()
            for (index, level) in levels.enumerated() {
                let height = 3 + (bounds.height - 3) * level
                let bar = NSRect(x: 6 * CGFloat(index), y: (bounds.height - height) / 2, width: 3, height: height)
                NSBezierPath(roundedRect: bar, xRadius: 1.5, yRadius: 1.5).fill()
            }
        }
    }
}
