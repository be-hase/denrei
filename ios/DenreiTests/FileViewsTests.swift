import DenreiKit
import Foundation
import Testing
import UIKit
import WebKit

@testable import Denrei

/// Pages on the Mac that a reply names, as the app shows them.
@MainActor
struct FileViewsTests {
    private final class Mac {
        var files: [String?: (Data, String)] = [:]
        var asked: [String?] = []
    }

    private func loader(_ mac: Mac, name: String = "売上 report.html") -> PageLoader {
        PageLoader(name: name) { asset in
            mac.asked.append(asset)
            guard let file = mac.files[asset] else { throw AttachmentTransfer.Failure.refused(code: "not_found", message: nil) }
            return file
        }
    }

    private func until(_ what: () async throws -> Bool) async throws {
        for _ in 0..<200 {
            if try await what() { return }
            try await Task.sleep(for: .milliseconds(50))
        }
        Issue.record("it took too long")
    }

    @Test func aPageComesWithWhatItNeeds() async throws {
        let mac = Mac()
        let html = """
            <title>売上</title><link rel="stylesheet" href="css/a.css"><p id="p">hi</p>
            <img id="i" src="img/a%20b.png"><img id="gone" src="gone.png"><script src="./a.js"></script>
            """
        let png = UIGraphicsImageRenderer(size: CGSize(width: 3, height: 2), format: {
            let f = UIGraphicsImageRendererFormat()
            f.scale = 1
            return f
        }()).pngData { $0.fill(CGRect(x: 0, y: 0, width: 3, height: 2)) }
        mac.files = [
            nil: (Data(html.utf8), "text/html"), "css/a.css": (Data("p { color: rgb(1, 2, 3) }".utf8), "text/css"),
            "img/a b.png": (png, "image/png"), "a.js": (Data("window.ran = '日本'".utf8), "text/javascript"),
        ]
        let page = loader(mac)
        page.load()
        try await until { page.state == .shown && page.view.isLoading == false }
        let seen = try await page.view.evaluateJavaScript(
            "[document.title, getComputedStyle(p).color, i.naturalWidth, gone.naturalWidth, window.ran].join('|')") as? String
        #expect(seen == "売上|rgb(1, 2, 3)|3|0|日本")
        #expect(Set(mac.asked) == [nil, "css/a.css", "img/a b.png", "gone.png", "a.js"])

        // Read again, as it is on the Mac now.
        mac.files[nil] = (Data("<title>new</title>".utf8), "text/html")
        page.load()
        try await until { try await page.view.evaluateJavaScript("document.title") as? String == "new" }
    }

    @Test func aPageThatIsGoneSaysSo() async throws {
        let page = loader(Mac())
        page.load()
        try await until { page.state != .loading }
        #expect(page.state == .failed(String(localized: "The Mac no longer has this file.")))
    }

    @Test func aPageLeadsNowhereElse() async throws {
        let mac = Mac()
        mac.files[nil] = (Data("<title>here</title><script>location = 'other.html'</script>".utf8), "text/html")
        mac.files["other.html"] = (Data("<title>there</title>".utf8), "text/html")
        let page = loader(mac)
        page.load()
        try await until { page.state == .shown && page.view.isLoading == false }
        try await Task.sleep(for: .milliseconds(300))
        #expect(try await page.view.evaluateJavaScript("document.title") as? String == "here")
        #expect(mac.asked == [nil])
    }

    /// A page that asks for one image after another, until it is closed.
    @Test func aClosedPageAsksForNothingMore() async throws {
        let mac = Mac()
        let html = "<script>let n = 0; setInterval(() => { new Image().src = 'i' + n++ + '.png' }, 20)</script>"
        mac.files[nil] = (Data(html.utf8), "text/html")
        weak var gone: PageLoader?
        weak var view: WKWebView?
        do {
            let page = loader(mac)
            (gone, view) = (page, page.view)
            page.load()
            try await until { mac.asked.count > 5 }
            page.close()
        }
        let asked = mac.asked.count
        try await until { gone == nil && view == nil }
        try await Task.sleep(for: .milliseconds(300))
        #expect(mac.asked.count == asked)
    }

    @Test func aPageCantPostItselfElsewhere() async throws {
        let mac = Mac()
        let html = "<title>here</title><form method=post action='https://example.invalid/'></form><script>document.forms[0].submit()</script>"
        mac.files[nil] = (Data(html.utf8), "text/html")
        let page = loader(mac)
        page.load()
        try await until { page.state == .shown && page.view.isLoading == false }
        try await Task.sleep(for: .milliseconds(300))
        #expect(page.state == .shown)
        #expect(try await page.view.evaluateJavaScript("document.title") as? String == "here")
    }

    @Test func onlyItsOwnAddressesAreTheMacs() {
        let page = loader(Mac(), name: "a.html")
        #expect(page.asset(URL(string: "denrei-page://mac/a.html#top")!) == .some(nil))
        #expect(page.asset(URL(string: "denrei-page://mac/img/a%20b.png")!) == "img/a b.png")
        #expect(page.asset(URL(string: "denrei-page://other/a.html")!) == nil)
        #expect(page.asset(URL(string: "https://mac/a.html")!) == nil)
    }

    @Test func aReplyKeepsTheFilesItNames() {
        let page = NamedFile(path: "/a.html", mime: "text/html", bytes: 1)
        #expect(ReplyFiles(session: "claude:a", seq: 1, files: []) == nil)
        #expect(ReplyFiles(session: "claude:a", seq: 1, files: [NamedFile(path: "/a.pdf", mime: "application/pdf", bytes: 1)]) == nil)
        #expect(ReplyFiles(session: "claude:a", seq: 1, files: [page])?.files == [page])
    }
}
