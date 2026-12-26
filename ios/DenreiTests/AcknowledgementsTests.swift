import Foundation
import Testing
@testable import Denrei

/// The licenses Settings shows: the app carries ThirdPartyNotices.txt, which starts with
/// denrei's own license and lists the crates of denrei-rtc.
@MainActor
struct AcknowledgementsTests {
    @Test func theAppCarriesTheNotices() throws {
        let text = try #require(AcknowledgementsView.notices)
        #expect(text.hasPrefix("Denrei: licenses\n\nDenrei (MIT OR Apache-2.0)\n"))
        #expect(text.contains("Copyright (c) 2026 be-hase"))
        #expect(text.contains("\nRust standard library (Apache-2.0 OR MIT)\n"))
        #expect(text.contains("\nstr0m 0.26.0 (MIT OR Apache-2.0)\n"))
        #expect(text.contains("Permission is hereby granted, free of charge"))
        #expect(text.contains("Apache License"))
    }
}
