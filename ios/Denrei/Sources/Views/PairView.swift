import DenreiKit
import SwiftUI
import VisionKit

/// Pairing: scan (or paste) the link from `denrei pair`, compare the six words with the Mac,
/// then confirm them here and at the Mac, in either order. A link opened from outside the app
/// is only started once the user says to, and the Mac pairs only once the user says the
/// words match here (and at the Mac): it answers once both have.
struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(AppLock.self) private var lock

    let initialLink: String?

    private enum Step {
        case scan
        /// A link opened from outside the app (another app, a web page, the camera): nothing
        /// goes out until the user continues.
        case ask(String)
        case connecting
        /// The Mac shows the words too, under its name: the user compares them, and sees any
        /// namesake warning, before Words match.
        case compare(PairingAttempt)
        /// The user said the words match: waiting for the Mac's user to say so too.
        case waiting(PairingAttempt)
        case done(String)
        case failed(String)
    }

    @State private var step: Step = .scan
    @State private var linkText = ""
    @State private var name = Settings.shared.deviceName
    @State private var task: Task<Void, Never>?
    /// Counts the attempts, so a finished one can tell whether another has started since.
    @State private var attempt = 0
    /// The attempt given up here (Cancel, Close, or the sheet closed): what its pairing still
    /// says is no longer taken.
    @State private var givenUp = 0
    /// Dismissed by this view: no new link starts here.
    @State private var leaving = false
    /// The pairing of the latest attempt.
    @State private var pairing: PairingAttempt?

    private var cancels: Bool {
        switch step {
        case .ask, .compare, .waiting: true
        case .scan, .connecting, .done, .failed: false
        }
    }

    var body: some View {
        NavigationStack {
            Form {
                content
            }
            .navigationTitle("Pair a Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    // While a pairing is asked about or under way, the one way to stop it.
                    Button(cancels ? "Cancel" : "Close") { close() }
                }
            }
        }
        .onAppear {
            if name.isEmpty { name = String(localized: "My iPhone") }
            if let written = model.pairingWritten {
                (linkText, name) = written
                model.pairingWritten = nil
            }
            if let initialLink { offer(initialLink) }
        }
        .interactiveDismissDisabled(isBusy)
        .onDisappear {
            // Closed by the system (the app locked) or swiped away: an attempt in progress
            // ends with it. A pairing shown says so to the Mac. One that still connects, and that
            // the user didn't close, gives its link back if it is still good, for the list to
            // open the sheet again with it, unless another has come since.
            giveUp(givingLinkBack: !leaving)
            task?.cancel()
            // Not closed by the user: asked again when the list opens the sheet again.
            if case .ask(let link) = step, !leaving, model.pendingLink == nil { model.pendingLink = link }
        }
        .onChange(of: lock.locked) { _, locked in
            // The list closes the sheet: what is written waits for the next one.
            guard locked, !leaving else { return }
            var link = ""
            if case .scan = step { link = linkText }
            model.pairingWritten = (link, name)
        }
        .onChange(of: model.pendingLink) { _, link in
            // Busy with another link: this one waits until that attempt is over. A sheet
            // that is closing leaves it to the list, which opens the sheet again.
            if let link, !leaving, !lock.locked { offer(link) }
        }
    }

    private var isBusy: Bool {
        switch step {
        case .ask, .connecting, .compare, .waiting: true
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
                Section {
                    QRScanner { start($0) }
                        .frame(height: 280)
                        .listRowInsets(EdgeInsets())
                } header: {
                    Text("Scan the QR code from your Mac")
                } footer: {
                    Text("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code.")
                }
            }
            Section {
                TextField("denrei://pair?…", text: $linkText, axis: .vertical)
                    .font(.footnote.monospaced())
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                PasteButton(payloadType: String.self) { strings in
                    if let s = strings.first { linkText = s }
                }
                Button("Pair") { start(linkText) }
                    .disabled(linkText.isEmpty)
            } header: {
                Text("Or paste the link")
            } footer: {
                if !DataScannerViewController.isSupported {
                    Text("Choose Pair a New Device in the Denrei menu on your Mac, then copy the link below its QR code.")
                }
            }
        case .ask(let link):
            Section {
                Text("A pairing link was opened. Pair this device with the Mac that shows it?")
            } footer: {
                Text("Continue only if you have just started pairing on your own Mac. Nothing is sent before you do.")
            }
            Section("Device name") {
                TextField("Name shown at the Mac", text: $name)
                    .textInputAutocapitalization(.words)
            }
            Section {
                ProminentButton("Continue") { start(link) }
            }
            .listRowBackground(Color.clear)
            .listRowInsets(EdgeInsets())
        case .connecting:
            HStack {
                ProgressView()
                Text("Connecting to the Mac…")
            }
        case .compare(let pairing):
            PairingWords(words: pairing.words, mac: pairing.hostName)
            if model.namesake(id: pairing.host, name: pairing.hostName) != nil {
                Section {
                    Label("A Mac named \(pairing.hostName) is already paired. Unless you have just started pairing on another Mac of that name, tap Cancel.",
                          systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(Color.badText)
                }
            }
            Section {
                ProminentButton("Words match") { wordsMatched() }
            }
            .listRowBackground(Color.clear)
            .listRowInsets(EdgeInsets())
        case .waiting(let pairing):
            PairingWords(words: pairing.words, mac: pairing.hostName, matched: true)
            Section {
                HStack {
                    ProgressView()
                    Text("Waiting for the Mac…")
                }
            }
        case .done(let host):
            Label("Paired with \(host)", systemImage: "checkmark.circle.fill")
                .foregroundStyle(Color.goodText)
            Button("Done") { leave() }
        case .failed(let why):
            Label(why, systemImage: "xmark.octagon.fill").foregroundStyle(Color.badText)
            Button("Try again") { step = .scan }
        }
    }

    /// Asks whether to pair with a link opened from outside the app. False if an attempt is
    /// under way: the link then stays pending, and is taken when that attempt is over. A link
    /// still being asked about gives way to the newer one.
    @discardableResult
    private func offer(_ text: String) -> Bool {
        switch step {
        case .scan, .ask, .failed, .done: break
        case .connecting, .compare, .waiting: return false  // one attempt at a time
        }
        // An earlier attempt still on its success screen doesn't close the sheet under it.
        attempt += 1
        // Taken now that it is asked about; it starts only if the user continues.
        if model.pendingLink == text { model.pendingLink = nil }
        step = .ask(text)
        return true
    }

    /// Starts pairing with `text`: a link the user scanned or pasted here, or one they chose
    /// to continue with. False if an attempt is under way.
    @discardableResult
    private func start(_ text: String) -> Bool {
        switch step {
        case .scan, .ask, .failed, .done: break
        case .connecting, .compare, .waiting: return false  // one attempt at a time
        }
        attempt += 1
        let mine = attempt
        // Taken now that its attempt starts (or fails at once). The ticket is single-use, so
        // a link isn't retried later.
        if model.pendingLink == text { model.pendingLink = nil }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let pairing: PairingAttempt
        do {
            pairing = try model.pair(text, name: name)
        } catch {
            step = .failed(error.words().text)
            return true
        }
        self.pairing = pairing
        Settings.shared.deviceName = name
        step = .connecting
        task = Task {
            do {
                try await pairing.compared()
                step = .compare(pairing)
                let host = try await pairing.outcome()
                // Both sides confirmed, so the Mac has this device now: kept here, or else
                // unpaired again so the Mac drops it too.
                if store(host) {
                    await moveOn(from: mine)
                } else {
                    model.unpairStray(host)
                }
            } catch {
                // Given up here: the Mac was told, and there is nothing to show.
                if givenUp == mine { return }
                step = .failed(error.words(for: .pair).text)
                startPendingLink()
            }
        }
        return true
    }

    /// Words match: the Mac is told, and pairs once its user says so too (they may have
    /// already).
    private func wordsMatched() {
        guard case .compare(let pairing) = step else { return }
        step = .waiting(pairing)
        pairing.confirm()
    }

    /// Gives up the pairing under way, if any: the Mac is told once it shows the words. A host
    /// its confirmation paired meanwhile is unpaired again.
    private func giveUp(givingLinkBack: Bool = false) {
        guard isBusy, let pairing, givenUp != attempt else { return }
        givenUp = attempt
        pairing.giveUp(givingLinkBack: givingLinkBack)
    }

    /// Adds the Mac both sides confirmed. False if it wasn't: the sheet is closing (the app
    /// locked), or it couldn't be stored, and then a link that arrived meanwhile is offered.
    private func store(_ host: PairedHost) -> Bool {
        guard !leaving, !lock.locked, !Task.isCancelled else { return false }
        do {
            try model.add(host)
        } catch {
            step = .failed(error.words().text)
            startPendingLink()
            return false
        }
        // Paired again, it keeps the user's name for it.
        step = .done(model.host(host.id.text)?.hostName ?? host.name)
        return true
    }

    /// After a Mac was added: a link that arrived meanwhile, or else the sheet closes.
    private func moveOn(from mine: Int) async {
        try? await Task.sleep(for: .seconds(1.5))
        // Another link may have started meanwhile: then this sheet is its.
        guard attempt == mine else { return }
        if !startPendingLink() { leave() }
    }

    /// Offers a link that arrived while the last attempt ran. False if none was taken.
    @discardableResult
    private func startPendingLink() -> Bool {
        guard !Task.isCancelled, !leaving, !lock.locked, let link = model.pendingLink else {
            return false
        }
        return offer(link)
    }

    /// Closes the sheet. A pairing under way is given up.
    private func close() {
        giveUp()
        task?.cancel()
        leave()
    }

    private func leave() {
        leaving = true
        dismiss()
    }
}

/// The six words to compare with the Mac's, in their order: in rows, as many as fit. `mac` is
/// the name the Mac gave with them; `matched`, that the user said they match here.
struct PairingWords: View {
    let words: [String]
    var mac: String?
    var matched = false

    var body: some View {
        Section {
            ViewThatFits(in: .horizontal) {
                ForEach([6, 3, 2, 1], id: \.self) { grid($0) }
            }
            .font(.title3.monospaced().bold())
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(words.enumerated().map { "\($0.offset + 1) \($0.element)" }.joined(separator: ", "))
        } header: {
            // Which Mac, when it has said its name.
            if let mac { Text("Check the words of \(mac)") } else { Text("Check the words") }
        } footer: {
            if let mac, matched {
                Text("Confirm the same words on \(mac) too.")
            } else if let mac {
                Text("\(mac) shows six words. If they are the same, tap Words match, and confirm them on the Mac too. If not, tap Cancel: someone else may be pairing.")
            } else {
                Text("The Mac shows six words. If they are the same, tap Words match and confirm at the Mac. If not, tap Cancel: someone else may be pairing.")
            }
        }
    }

    private func grid(_ columns: Int) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 8) {
            ForEach(Array(stride(from: 0, to: words.count, by: columns)), id: \.self) { start in
                GridRow {
                    // By place: a word may come up twice.
                    // Numbered, as the Mac numbers them.
                    ForEach(start..<min(start + columns, words.count), id: \.self) { i in
                        HStack(alignment: .firstTextBaseline, spacing: 6) {
                            Text(verbatim: "\(i + 1)").font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                            Text(words[i])
                        }
                        .fixedSize()
                    }
                }
            }
        }
    }
}

/// The camera, reading QR codes until one is a denrei link.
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
                guard !done, let text = code.payloadStringValue, text.hasPrefix("denrei://pair") else { continue }
                done = true
                scanner.stopScanning()
                found(text)
            }
        }
    }
}

/// The step's one action: full width, prominent.
struct ProminentButton: View {
    let title: LocalizedStringKey
    let action: () -> Void

    init(_ title: LocalizedStringKey, action: @escaping () -> Void) {
        self.title = title
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Text(title).frame(maxWidth: .infinity)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.large)
    }
}
