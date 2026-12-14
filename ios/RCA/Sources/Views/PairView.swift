import RCAKit
import SwiftUI
import VisionKit

/// Pairing: scan (or paste) the link from `rca pair`, compare the six words with the Mac,
/// then wait for the confirmation there.
struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    let initialLink: String?

    private enum Step {
        case scan
        case connecting
        case compare(words: [String], pairing: Pairing)
        case done(String)
        case failed(String)
    }

    @State private var step: Step = .scan
    @State private var linkText = ""
    @State private var name = Settings.shared.deviceName
    @State private var task: Task<Void, Never>?

    var body: some View {
        NavigationStack {
            Form {
                content
            }
            .navigationTitle("Pair a Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { close() }
                }
            }
        }
        .onAppear {
            if name.isEmpty { name = String(localized: "My iPhone") }
            if let initialLink { start(initialLink) }
        }
        .interactiveDismissDisabled(isBusy)
        .onDisappear {
            // Closed by the system (the app locked): an attempt in progress ends with it.
            task?.cancel()
            if case let .compare(_, pairing) = step {
                Task { await pairing.cancel() }
            }
        }
        .onChange(of: model.pendingLink) { _, link in
            if let link { start(link) }
        }
    }

    private var isBusy: Bool {
        switch step {
        case .connecting, .compare: true
        default: false
        }
    }

    @ViewBuilder
    private var content: some View {
        switch step {
        case .scan:
            Section("Device name") {
                TextField("Name shown at the Mac", text: $name)
                    .textInputAutocapitalization(.words)
            }
            if DataScannerViewController.isSupported {
                Section("Scan the QR code from rca pair") {
                    QRScanner { start($0) }
                        .frame(height: 280)
                        .listRowInsets(EdgeInsets())
                }
            }
            Section("Or paste the link") {
                TextField("rca://pair?…", text: $linkText, axis: .vertical)
                    .font(.footnote.monospaced())
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                PasteButton(payloadType: String.self) { strings in
                    if let s = strings.first { linkText = s }
                }
                Button("Pair") { start(linkText) }
                    .disabled(linkText.isEmpty)
            }
        case .connecting:
            HStack {
                ProgressView()
                Text("Connecting to the Mac…")
            }
        case let .compare(words, _):
            Section {
                Text(words.joined(separator: "  "))
                    .font(.title3.monospaced().bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 8)
                    .accessibilityLabel(words.joined(separator: ", "))
            } header: {
                Text("Check the words")
            } footer: {
                Text("The Mac shows six words. If they are the same, press y there. If not, press n: someone else may be pairing.")
            }
            HStack {
                ProgressView()
                Text("Waiting for the Mac…")
            }
        case .done(let host):
            Label("Paired with \(host)", systemImage: "checkmark.circle.fill")
                .foregroundStyle(.green)
            Button("Done") { dismiss() }
        case .failed(let why):
            Label(why, systemImage: "xmark.octagon.fill").foregroundStyle(.red)
            Button("Try again") { step = .scan }
        }
    }

    private func start(_ text: String) {
        switch step {
        case .scan, .failed: break
        default: return  // one attempt at a time
        }
        let link: PairingLink
        do {
            link = try PairingLink(text.trimmingCharacters(in: .whitespacesAndNewlines))
        } catch {
            step = .failed(String(localized: "This is not an rca pairing link (\(error.description))."))
            return
        }
        // The ticket is single-use: a link that started an attempt isn't retried later.
        if model.pendingLink == text { model.pendingLink = nil }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        Settings.shared.deviceName = name
        step = .connecting
        task = Task {
            do {
                let keys = try model.deviceKeys()
                let pairing = try await Pairing.start(link, keys: keys, name: name, model: AppModel.model)
                step = .compare(words: pairing.words, pairing: pairing)
                let host = try await pairing.outcome()
                // The sheet closed meanwhile (for example, the app locked): not added.
                try Task.checkCancellation()
                model.add(host)
                step = .done(host.name)
                try? await Task.sleep(for: .seconds(1.5))
                dismiss()
            } catch let error as ConnectionError {
                step = .failed(Self.explain(error))
            } catch {
                step = .failed(String(describing: error))
            }
        }
    }

    private func close() {
        task?.cancel()
        if case let .compare(_, pairing) = step {
            Task { await pairing.cancel() }
        }
        dismiss()
    }

    private static func explain(_ error: ConnectionError) -> String {
        switch error {
        case .hostOffline:
            String(localized: "The Mac isn't connected to the relay. Is rca running there?")
        case .relay(code: "unauthorized", _), .relayClosed(code: 4003, _):
            String(localized: "The relay refused the link. It may have expired: run rca pair again.")
        case .pairingRefused(let why):
            String(localized: "Not paired: \(why)")
        default:
            error.description
        }
    }
}

/// The camera, reading QR codes until one is an rca link.
private struct QRScanner: UIViewControllerRepresentable {
    let found: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            isHighlightingEnabled: true
        )
        scanner.delegate = context.coordinator
        try? scanner.startScanning()
        return scanner
    }

    func updateUIViewController(_ controller: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(_ controller: DataScannerViewController, coordinator: Coordinator) {
        controller.stopScanning()
    }

    func makeCoordinator() -> Coordinator { Coordinator(found: found) }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        let found: (String) -> Void
        private var done = false

        init(found: @escaping (String) -> Void) { self.found = found }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem],
                         allItems: [RecognizedItem]) {
            for case .barcode(let code) in items {
                guard !done, let text = code.payloadStringValue, text.hasPrefix("rca://pair") else { continue }
                done = true
                scanner.stopScanning()
                found(text)
            }
        }
    }
}
