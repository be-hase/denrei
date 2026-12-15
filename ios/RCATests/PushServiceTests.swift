import Foundation
import RCAKit
import Testing
@testable import RCA

@MainActor
struct PushServiceTests {
    @Test func aPlaceholderGatewayIsNone() {
        #expect(PushConfig.configured("https://gateway.example.invalid") == nil)
        #expect(PushConfig.configured("https://invalid") == nil)
        #expect(PushConfig.configured("") == nil)
        #expect(PushConfig.configured("https://rca-gateway.example.workers.dev") == "https://rca-gateway.example.workers.dev")
    }

    @Test func aChallengeIsAnsweredWhileFresh() {
        let t: UInt64 = 1_765_700_000
        #expect(PushSchedule.fresh(challenge: t, now: t))
        #expect(PushSchedule.fresh(challenge: t, now: t + 599))
        #expect(!PushSchedule.fresh(challenge: t, now: t + 600))
        // A gateway clock a little ahead is allowed; far ahead is not.
        #expect(PushSchedule.fresh(challenge: t + 60, now: t))
        #expect(!PushSchedule.fresh(challenge: t + 61, now: t))
    }

    @Test func retriesBackOff() {
        #expect(PushSchedule.bindDelay(attempts: 0) == 300)
        #expect(PushSchedule.bindDelay(attempts: 3) == 480)
        #expect(PushSchedule.bindDelay(attempts: 20) == 3600)
        #expect(PushSchedule.resendDelay(attempts: 0) == 60)
        #expect(PushSchedule.resendDelay(attempts: 20) == 6 * 3600)

        var schedule = PushSchedule()
        #expect(schedule.due(0))
        schedule.tried(now: 1000, delay: PushSchedule.resendDelay)
        #expect(!schedule.due(1059) && schedule.due(1060))
        schedule.tried(now: 1060, delay: PushSchedule.resendDelay)
        #expect(schedule.next == 1060 + 120)
        // The gateway's Retry-After wins when it is longer.
        schedule.tried(now: 2000, delay: PushSchedule.resendDelay, retryAfter: 3600)
        #expect(schedule.next == 5600)
        schedule.reset()
        #expect(schedule.due(0))
    }

    @Test func keepsTheRegistrationOfThisBuildOnly() throws {
        let url = URL.temporaryDirectory.appending(path: "push-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: url) }
        let config = PushConfig(env: "sandbox", topic: "com.example.rca", gateway: "https://gateway.example.test")
        let service = PushService(config: config, url: url)
        #expect(service.status == .waitingForToken)
        service.registered(token: Data([0xAB, 0x01]))
        #expect(service.registration.token == "ab01")

        // Stored, and read back by the same build.
        #expect(PushService(config: config, url: url).registration.token == "ab01")
        // Another environment: the token isn't for it.
        var production = config
        production.env = "production"
        #expect(PushService(config: production, url: url).registration.token == nil)
        // No gateway: nothing to bind with.
        #expect(PushService(config: PushConfig(env: "sandbox", topic: "com.example.rca", gateway: nil), url: url).status
            == .unconfigured)
    }

    @Test func ignoresPushesThatArentForIt() async {
        let url = URL.temporaryDirectory.appending(path: "push-\(UUID().uuidString).json")
        let service = PushService(config: PushConfig(env: "sandbox", topic: "t", gateway: nil), url: url)
        #expect(await service.received(["aps": ["content-available": 1]]) == .noData)
        let challenge: [AnyHashable: Any] = ["rca": ["v": 1, "bind": ["c": Base64URL.encode(Data(count: 32)), "t": 1]]]
        // No gateway in this build: a challenge isn't answered.
        #expect(await service.received(challenge) == .noData)
    }
}
