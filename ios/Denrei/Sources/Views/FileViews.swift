import DenreiKit
import SwiftUI
import WebKit

/// The pages and images on the Mac that a reply names, under it: each opens on the whole screen.
struct FileCards: View {
    let reply: ReplyFiles
    @State private var viewing: Viewing?
    @Environment(\.displayScale) private var scale

    private struct Viewing: Identifiable {
        let file: NamedFile
        var id: String { file.path }
    }

    var body: some View {
        VStack(spacing: 8) {
            ForEach(reply.files, id: \.path) { file in
                Button { viewing = Viewing(file: file) } label: {
                    HStack(spacing: 10) {
                        Image(systemName: file.kind == .page ? "safari" : "photo")
                            .font(.title3).foregroundStyle(.tint).frame(minWidth: 28)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(file.name).font(.subheadline.weight(.medium)).lineLimit(2).truncationMode(.middle)
                            Text(verbatim: "\(kind(file)) · \(file.bytes.formatted(.byteCount(style: .file)))")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 0)
                        Image(systemName: "chevron.right").font(.footnote).foregroundStyle(.tertiary)
                    }
                    .padding(12)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.separator), lineWidth: 1 / scale))
                .accessibilityElement(children: .combine)
            }
        }
        .fullScreenCover(item: $viewing) { viewing in
            switch viewing.file.kind {
            case .image: ImageViewer { try await $0.file(viewing.file.path, of: reply).data }
            default: PageViewer(file: viewing.file, reply: reply)
            }
        }
    }

    private func kind(_ file: NamedFile) -> String {
        switch file.mime {
        case "text/html": "HTML"
        case "image/svg+xml": "SVG"
        default: String(localized: "Image")
        }
    }
}

/// A page on the Mac, as it is there now.
private struct PageViewer: View {
    let file: NamedFile
    let reply: ReplyFiles
    @Environment(HostConnection.self) private var host
    @Environment(AppLock.self) private var lock
    @Environment(\.dismiss) private var dismiss
    @State private var page: PageLoader?

    var body: some View {
        NavigationStack {
            ZStack {
                if let page {
                    PageWebView(page: page).ignoresSafeArea(edges: .bottom)
                        .opacity(page.state == .shown ? 1 : 0)
                    switch page.state {
                    case .loading: ProgressView()
                    case .failed(let why):
                        ContentUnavailableView("Couldn't open the file", systemImage: "doc", description: Text(why))
                    case .shown: EmptyView()
                    }
                }
            }
            .navigationTitle(file.name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Reload", systemImage: "arrow.clockwise") { page?.load() }
                        .disabled(page?.state == .loading)
                }
                ToolbarItem(placement: .topBarTrailing) { Button(role: .close) { dismiss() } }
            }
        }
        .onAppear {
            guard page == nil else { return }
            page = PageLoader(name: file.name) { [host, file, reply] asset in
                try await host.file(file.path, of: reply, asset: asset)
            }
            page?.load()
        }
        .onDisappear {
            page?.close()
            page = nil
        }
        .onChange(of: lock.locked) { _, locked in
            if locked { dismiss() }
        }
    }
}

private struct PageWebView: UIViewRepresentable {
    let page: PageLoader
    func makeUIView(context: Context) -> WKWebView { page.view }
    func updateUIView(_ view: WKWebView, context: Context) {}
}

/// A web view that shows one page of the Mac's. The page and the files beside it come over the
/// channel, under a scheme of their own; what it takes from the web, the web view loads itself. It
/// has no part in the app, keeps nothing, and leads nowhere else: a link opens in the browser.
@MainActor @Observable
final class PageLoader: NSObject {
    enum State: Equatable {
        case loading, shown
        case failed(String)
    }

    static let scheme = "denrei-page"

    /// Gets the page (`nil`), or a file it needs, by its path from the page's directory.
    typealias Fetch = @MainActor (_ asset: String?) async throws -> (data: Data, mime: String)

    private(set) var state = State.loading
    @ObservationIgnored private let url: URL
    @ObservationIgnored private let fetch: Fetch
    @ObservationIgnored private var closed = false
    /// What is on its way for the web view.
    @ObservationIgnored private var tasks: [ObjectIdentifier: Task<Void, Never>] = [:]
    @ObservationIgnored private(set) lazy var view: WKWebView = {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.allowsInlineMediaPlayback = true
        configuration.setURLSchemeHandler(Handler(loader: self), forURLScheme: Self.scheme)
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = self
        view.uiDelegate = self
        view.allowsLinkPreview = false
        return view
    }()

    init(name: String, fetch: @escaping Fetch) {
        var parts = URLComponents()
        parts.scheme = Self.scheme
        parts.host = "mac"
        parts.path = "/" + name
        url = parts.url!
        self.fetch = fetch
    }

    func load() {
        state = .loading
        view.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalAndRemoteCacheData))
    }

    /// Stops the page for good: it asks the Mac for nothing more.
    func close() {
        closed = true
        view.stopLoading()
        for task in tasks.values { task.cancel() }
        tasks = [:]
    }

    /// The file that `url` stands for: `.some(nil)` for the page itself; `nil` when it is of
    /// another place.
    func asset(_ url: URL) -> String?? {
        guard url.scheme == Self.scheme, url.host() == self.url.host() else { return nil }
        let path = url.path(percentEncoded: false)
        return .some(path == self.url.path(percentEncoded: false) ? nil : String(path.drop { $0 == "/" }))
    }

    private static func reason(_ error: any Error) -> String {
        switch error {
        case AttachmentTransfer.Failure.refused("not_found", _): String(localized: "The Mac no longer has this file.")
        case AttachmentTransfer.Failure.refused("too_large", _): String(localized: "The file is too large to open here.")
        case AttachmentTransfer.Failure.refused("busy", _): String(localized: "The Mac couldn't read the file. It may be asking at the Mac for access to it.")
        case is ConnectionError: String(localized: "Not connected to the Mac.")
        default: error.userText
        }
    }

    /// The response to a request of the page's. Text without a charset of its own is UTF-8 when
    /// it reads as that.
    static func response(_ url: URL, _ data: Data, _ mime: String) -> URLResponse {
        let text = mime.hasPrefix("text/") || mime == "image/svg+xml"
        let type = text && String(data: data, encoding: .utf8) != nil ? mime + "; charset=utf-8" : mime
        return HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: [
            "Content-Type": type, "Content-Length": String(data.count), "Cache-Control": "no-store",
        ])!
    }
}

/// Takes the web view's requests to the loader. A web view keeps its handler, and the loader its web
/// view: without this between them, a page would run on after it closed.
private final class Handler: NSObject, WKURLSchemeHandler {
    private weak var loader: PageLoader?

    init(loader: PageLoader) { self.loader = loader }

    func webView(_ webView: WKWebView, start task: any WKURLSchemeTask) {
        guard let loader else { return task.didFailWithError(URLError(.cancelled)) }
        loader.start(task)
    }

    func webView(_ webView: WKWebView, stop task: any WKURLSchemeTask) { loader?.stop(task) }
}

extension PageLoader {
    fileprivate func start(_ task: any WKURLSchemeTask) {
        let id = ObjectIdentifier(task)
        guard !closed, let url = task.request.url, let asset = asset(url) else {
            return task.didFailWithError(URLError(.unsupportedURL))
        }
        tasks[id] = Task {
            // A task the web view stopped takes nothing more.
            do {
                let got = try await fetch(asset)
                guard tasks.removeValue(forKey: id) != nil else { return }
                task.didReceive(Self.response(url, got.data, got.mime))
                task.didReceive(got.data)
                task.didFinish()
            } catch {
                guard tasks.removeValue(forKey: id) != nil else { return }
                if asset == nil { state = .failed(Self.reason(error)) }
                task.didFailWithError(URLError(.resourceUnavailable))
            }
        }
    }

    fileprivate func stop(_ task: any WKURLSchemeTask) {
        tasks.removeValue(forKey: ObjectIdentifier(task))?.cancel()
    }
}

extension PageLoader: WKNavigationDelegate, WKUIDelegate {
    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
        guard let url = action.request.url, !action.shouldPerformDownload else { return .cancel }
        // A frame in the page.
        if let frame = action.targetFrame, !frame.isMainFrame { return .allow }
        if action.targetFrame != nil, case .some(nil) = asset(url) { return .allow }
        if action.navigationType == .linkActivated { open(url) }
        return .cancel
    }

    func webView(
        _ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration, for action: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        nil
    }

    private func open(_ url: URL) {
        guard ["http", "https", "mailto"].contains(url.scheme?.lowercased()) else { return }
        UIApplication.shared.open(url)
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) { state = .shown }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: any Error) {
        if state == .loading, (error as? URLError)?.code != .cancelled { state = .failed(error.localizedDescription) }
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        state = .failed(String(localized: "The page stopped. It may be too heavy for this device."))
    }

    func webView(
        _ webView: WKWebView, decideMediaCapturePermissionsFor origin: WKSecurityOrigin, initiatedBy frame: WKFrameInfo,
        type: WKMediaCaptureType
    ) async -> WKPermissionDecision {
        .deny
    }
}
