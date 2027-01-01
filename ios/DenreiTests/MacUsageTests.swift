@testable import Denrei
import CryptoKit
import DenreiKit
import Foundation
import Testing

@MainActor struct MacUsageTests {
    private static func said(_ memory: Int, cpu: Double? = 0.24) throws -> MacUsage {
        let data = #"{\#(cpu.map { #""cpu":\#($0),"# } ?? "")"memory":{"used":\#(memory),"total":100}}"#
        return try #require(SessionCore.ask(CoreCall("usage", with: JSONDecoder().decode(JSONValue.self, from: Data(data.utf8)))))
    }

    @Test func theGraphsGoTwoMinutesBackAndStartOverAfterAGap() throws {
        var usage = UsageHistory()
        let start = Date(timeIntervalSince1970: 1_000)
        usage.take(try Self.said(50, cpu: nil), at: start)
        #expect(usage.latest?.cpu == nil && usage.latest?.again == 500 && usage.cpu.isEmpty)
        for n in 1...70 { usage.take(try Self.said(50 + n % 3), at: start.addingTimeInterval(Double(n) * 2)) }
        #expect(usage.latest?.cpu == 24 && usage.latest?.memory.percent == 51 && usage.latest?.disk == nil)
        #expect(usage.memory.count == 61 && usage.cpu.count == 61)
        #expect(usage.memory.first?.at == start.addingTimeInterval(20), "one at the edge of the two minutes")
        usage.take(try Self.said(80, cpu: nil), at: start.addingTimeInterval(200))
        #expect(usage.memory.map(\.percent) == [80] && usage.cpu.isEmpty)
        #expect(!usage.isOld(at: start.addingTimeInterval(210)) && usage.isOld(at: start.addingTimeInterval(211)))
    }

    @Test func aBatteryIsShownWhereThereIsOne() throws {
        #expect(try Self.said(50).battery == nil)
        let data = Data(#"{"memory":{"used":1,"total":2},"battery":{"charge":0.07,"plugged_in":false,"charging":false}}"#.utf8)
        let usage: MacUsage = try #require(SessionCore.ask(CoreCall("usage", with: JSONDecoder().decode(JSONValue.self, from: data))))
        let battery = try #require(usage.battery)
        #expect(battery.percent == 7 && battery.power == .battery && battery.room == .veryLow)
    }

    @Test func aMacThatDoesntKnowTheQuestionIsAskedOnce() async throws {
        let host = HostConnection(host: PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "Old Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil))
        var asked = 0
        host.demoAnswer = { op in
            guard case .hostUsage = op else { return nil }
            asked += 1
            return CommandResult(commandID: "c", ok: false, code: "unsupported", message: nil)
        }
        await host.followUsage()
        #expect(asked == 1 && host.usage.latest == nil)
    }

    @Test func aClosedPageAsksNoMore() async throws {
        let host = HostConnection(host: PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "Desk", boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil))
        var asked = 0
        host.demoAnswer = { op in
            guard case .hostUsage = op else { return nil }
            asked += 1
            return try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"command_id":"c","ok":true,"data":{"memory":{"used":1,"total":2}}}"#.utf8))
        }
        let page = Task { await host.followUsage() }
        #expect(await eventually { asked == 2 }, "the second comes soon, for the CPU")
        page.cancel()
        await page.value
        try await Task.sleep(for: .milliseconds(700))
        #expect(asked == 2 && host.usage.latest?.memory.percent == 50)
    }

    @Test func aPageClosedWithoutAConnectionIsDone() async {
        let host = HostConnection(host: PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "Desk", boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil))
        let page = Task { await host.followUsage() }
        page.cancel()
        await page.value
        #expect(host.usage.latest == nil)
    }
}
