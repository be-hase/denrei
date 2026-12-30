import DenreiKit
import Foundation
import SwiftUI

/// `/export`: a session's timeline as Markdown, written to a file to share
/// (docs/spec/07-ios-app.md#composer). Only what this device holds: the history it got
/// from the Mac, not the agent's whole transcript.
enum SessionExport {
    /// The Markdown: a heading with the session's name, a line with the agent, its
    /// directory and when it was exported, then each instruction and reply, tool calls as one
    /// line each, and what commands said. Notices are left out.
    static func markdown(title: String, agent: Agent, cwd: String, items: [TimelineItem], at date: Date) -> String {
        var out = ["# \(title)", "", "\(agent.displayName) · \(SessionHeader.short(cwd)) · \(stamp(date))"]
        var tools: [String] = []
        func flush() {
            guard !tools.isEmpty else { return }
            out += [""] + tools
            tools = []
        }
        for item in items {
            switch item.kind {
            case let .user(text, origin, attachments):
                flush()
                let who = origin == .pc ? String(localized: "You, at the Mac") : String(localized: "You")
                var body = text
                let images = attachments.count { $0.seconds == nil }
                if images > 0 {
                    body += (body.isEmpty ? "" : "\n\n") + String(localized: "(\(images) images)")
                }
                if images < attachments.count {
                    body += (body.isEmpty ? "" : "\n\n") + String(localized: "(1 video)")
                }
                out += ["", "## \(who) · \(time(item.at))", "", body]
            case let .assistant(markdown, _):
                flush()
                out += ["", "## \(agent.displayName) · \(time(item.at))", "", markdown]
            case .tool(let tool):
                let mark = tool.denied ? String(localized: "denied") : tool.ok == false ? String(localized: "failed") : nil
                tools.append("- `\(tool.summary.replacingOccurrences(of: "`", with: "'"))`" + (mark.map { " (\($0))" } ?? ""))
            case let .output(name, text, title, format):
                flush()
                let heading = title.map { "/\(name): \($0)" } ?? "/\(name)"
                let body = format == nil ? text : "```\(format == "diff" ? "diff" : "")\n\(text)\n```"
                out += ["", "## \(heading) · \(time(item.at))", "", body]
            case .notice:
                continue
            }
        }
        flush()
        return out.joined(separator: "\n") + "\n"
    }

    /// The file's name: the session's name and the date, without characters a file name
    /// can't have. "shop 2026-12-21.md".
    static func fileName(title: String, at date: Date) -> String {
        let bad = CharacterSet(charactersIn: "/\\:?%*|\"<>").union(.newlines).union(.controlCharacters)
        let name = title.unicodeScalars.map { bad.contains($0) ? "-" : String($0) }.joined()
            .trimmingCharacters(in: .whitespaces)
        let day = date.formatted(.iso8601.year().month().day())
        return "\(name.isEmpty ? "session" : String(name.prefix(80))) \(day).md"
    }

    /// Writes the session's Markdown to a file of its own in the temporary directory.
    @MainActor
    static func write(_ session: SessionModel, at date: Date = .now) throws -> ExportedFile {
        let s = session.summary
        let text = markdown(title: session.title, agent: s.agent, cwd: s.cwd, items: session.items, at: date)
        let directory = FileManager.default.temporaryDirectory.appending(path: "export/\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let url = directory.appending(path: fileName(title: session.title, at: date))
        try Data(text.utf8).write(to: url, options: .completeFileProtection)
        return ExportedFile(url: url)
    }

    private static func stamp(_ date: Date) -> String {
        date.formatted(date: .abbreviated, time: .shortened)
    }

    private static func time(_ date: Date) -> String {
        date.formatted(date: .omitted, time: .shortened)
    }
}

/// A file to share, while the share sheet shows it.
struct ExportedFile: Identifiable {
    let url: URL
    var id: URL { url }
}

/// The system's share sheet.
struct ShareSheet: UIViewControllerRepresentable {
    let items: [Any]

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }

    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}
