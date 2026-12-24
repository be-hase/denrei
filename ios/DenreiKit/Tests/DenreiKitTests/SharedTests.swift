import Foundation
import Testing
@testable import DenreiKit

/// What the app shares with its extensions.
struct SharedTests {
    private func session(_ id: String, _ label: String?, needsYou: Bool) -> SharedSessions.Session {
        .init(id: id, agent: "codex", label: label, dir: "app", rc: true, needsYou: needsYou, active: 1)
    }

    @Test func theWidgetGetsWhatItShowsAndTheLockScreenNoName() throws {
        let sessions = SharedSessions(hosts: [
            .init(id: "h1", name: "Mac", sessions: [session("s1", "Idle words", needsYou: false)]),
            .init(id: "h2", name: "Mini", sessions: [session("s2", "First words", needsYou: true), session("s3", "Other words", needsYou: true)]),
        ], updated: 5)
        let attention = SharedAttention(sessions)
        #expect(attention.count == 2 && attention.first == .init(host: "h2", session: "s2", name: "First words"))
        func json(_ a: SharedAttention) throws -> String { String(decoding: try JSONEncoder().encode(a), as: UTF8.self) }
        // The others' names don't leave the app.
        #expect(try !json(attention).contains("Idle") && !json(attention).contains("Other"))
        #expect(try !json(attention.onLockScreen).contains("words"))
        #expect(attention.onLockScreen.count == 2 && attention.onLockScreen.first?.session == "s2")
    }

    @Test func aSessionWithoutANameShowsItsAgentAndDirectory() {
        var sessions = SharedSessions(hosts: [.init(id: "h", name: "Mac", sessions: [session("s", nil, needsYou: true)])], updated: 5)
        let attention = SharedAttention(sessions)
        #expect(attention.first?.name == "Codex · app")
        // Only what it shows makes it another one.
        sessions.updated = 6
        #expect(attention.shows(SharedAttention(sessions)) && !attention.shows(nil))
        sessions.hosts[0].sessions[0].needsYou = false
        #expect(!attention.shows(SharedAttention(sessions)) && SharedAttention(sessions).first == nil)
    }
}
