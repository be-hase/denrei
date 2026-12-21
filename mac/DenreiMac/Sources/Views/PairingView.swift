import AppKit
import SwiftUI

/// Pairing: the QR code and its link, then the device and the six words to compare, the
/// wait for the device's own confirmation, then the outcome (docs/spec/06-security.md#pairing).
struct PairingView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var copied = false

    private var model: PairingModel { app.pairing }

    var body: some View {
        VStack(spacing: 16) {
            content
        }
        .padding(24)
        .frame(width: 420)
        .onAppear {
            if !model.isRunning { model.start() }
        }
        .onDisappear {
            // Closing the window ends the pairing, as quitting `denrei pair` does.
            model.cancel()
        }
    }

    @ViewBuilder private var content: some View {
        switch model.step {
        case .idle, .connecting:
            ProgressView("Opening a pairing…")
                .frame(height: 200)
        case .waiting(let link, let expires):
            waiting(link: link, expires: expires)
        case .compare(_, let name, let deviceModel, let words):
            compare(name: name, deviceModel: deviceModel, words: words)
        case .confirmed(let name, let deviceModel):
            confirmed(name: name, deviceModel: deviceModel)
        case .cancelling:
            ProgressView("Cancelling…")
                .frame(height: 200)
        case .done(let ok, let message):
            outcome(ok: ok, message: message)
        case .failed(let message):
            outcome(ok: false, message: message, failed: true)
        }
    }

    private func waiting(link: String, expires: Date) -> some View {
        VStack(spacing: 14) {
            Text("Scan with Your iPhone or iPad")
                .font(.title2.bold())
            Text("In the denrei app, tap + and scan this code.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
            QRCodeView(text: link)
                .frame(width: 260, height: 260)
            // For a device that can't scan the screen: the same content as a link, to open on it.
            HStack {
                Text("Can't scan? Open the pairing link on the device.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Spacer(minLength: 8)
                Button(copied ? "Copied" : "Copy Link") { copy(link) }
            }
            TimelineView(.periodic(from: .now, by: 1)) { context in
                if context.date < expires {
                    Text("Expires in \(Text(timerInterval: context.date...expires, countsDown: true))")
                        .font(.callout.monospacedDigit())
                        .foregroundStyle(.secondary)
                } else {
                    Text("The code expired.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
            }
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
        }
    }

    private func compare(name: String, deviceModel: String, words: [String]) -> some View {
        VStack(spacing: 16) {
            Text("Compare the words")
                .font(.title2.bold())
            VStack(spacing: 2) {
                Text(Self.printable(name))
                    .font(.headline)
                if !deviceModel.isEmpty {
                    Text(Self.printable(deviceModel))
                        .foregroundStyle(.secondary)
                }
            }
            Grid(horizontalSpacing: 18, verticalSpacing: 10) {
                ForEach(Array(stride(from: 0, to: words.count, by: 3)), id: \.self) { row in
                    GridRow {
                        ForEach(row..<min(row + 3, words.count), id: \.self) { i in
                            HStack(spacing: 6) {
                                Text("\(i + 1)")
                                    .foregroundStyle(.secondary)
                                    .monospacedDigit()
                                Text(Self.printable(words[i]))
                                    .font(.title3.monospaced().weight(.medium))
                            }
                            .gridColumnAlignment(.leading)
                        }
                    }
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity)
            .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 10))
            Text("Do the same six words show on the device? Choose Words Match only if they all match.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { model.answer(false) }
                    .keyboardShortcut(.cancelAction)
                // No default shortcut: matching words is to be checked, not confirmed by habit.
                Button("Words Match") { model.answer(true) }
                    .buttonStyle(.borderedProminent)
            }
        }
    }

    /// Confirmed here: waits for the device's confirmation, which the user can still cancel.
    private func confirmed(name: String, deviceModel: String) -> some View {
        VStack(spacing: 14) {
            ProgressView()
                .controlSize(.large)
            Text(Self.waiting(for: deviceModel))
                .font(.title2.bold())
            Text(Self.printable(name))
                .font(.headline)
            Text("The device is added once it confirms that the words match too.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { model.answer(false) }
                    .keyboardShortcut(.cancelAction)
            }
        }
        .frame(minHeight: 200)
    }

    static func waiting(for deviceModel: String) -> String {
        switch PairingModel.DeviceKind(model: deviceModel) {
        case .iPhone: String(localized: "Waiting for the iPhone…")
        case .iPad: String(localized: "Waiting for the iPad…")
        case .other: String(localized: "Waiting for the device…")
        }
    }

    private func outcome(ok: Bool, message: String, failed: Bool = false) -> some View {
        VStack(spacing: 14) {
            Image(systemName: ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                .font(.system(size: 44))
                .foregroundStyle(ok ? .green : .secondary)
            if ok {
                // The daemon's message names the device ("Paired with My iPhone"): it is the
                // headline, rather than a "Paired" above it.
                Text(Self.printable(message))
                    .font(.title2.bold())
                    .multilineTextAlignment(.center)
                VStack(spacing: 6) {
                    Text("To see a session on the device, run this in it:")
                        .foregroundStyle(.secondary)
                    // On lines of their own, so that a command is never broken across two.
                    Grid(alignment: .leading, verticalSpacing: 4) {
                        GridRow {
                            Text(verbatim: "/denrei:on").font(.body.monospaced())
                            Text(verbatim: "Claude Code").foregroundStyle(.secondary)
                        }
                        GridRow {
                            Text(verbatim: "$denrei:on").font(.body.monospaced())
                            Text(verbatim: "Codex").foregroundStyle(.secondary)
                        }
                    }
                    .textSelection(.enabled)
                }
            } else {
                Text("Not paired")
                    .font(.title2.bold())
                Text(Self.printable(message))
                    .multilineTextAlignment(.center)
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            HStack {
                // The daemon didn't answer: its log says why.
                if failed {
                    Button("Open Logs") { app.openLogs() }
                }
                Spacer()
                // A pairing that ended without a device needs a new code; one the daemon
                // couldn't open is tried again.
                Button(ok ? "Pair Another" : failed ? "Try Again" : "Show a New Code") { model.start() }
                Button("Done") { dismiss() }
                    .keyboardShortcut(.defaultAction)
            }
        }
    }

    private func copy(_ link: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(link, forType: .string)
        copied = true
        Task {
            try? await Task.sleep(for: .seconds(2))
            copied = false
        }
    }

    /// Names and words come from another device: control characters are dropped.
    static func printable(_ s: String) -> String {
        String(s.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0) }.map(Character.init))
    }
}
