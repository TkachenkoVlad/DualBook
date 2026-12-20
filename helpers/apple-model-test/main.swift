// A quick test of Apple's on-device model from a helper with no window
// (Lite milestone 1). Apple may limit a process with no window, in the
// background or on battery; this measures whether it does, and how the model
// does on the job the AI port will give it: classify one decoded transaction
// into a fixed list of event types. Confidence is agreement across five
// sampled runs. Only the on-device model is used, never Apple's cloud model
// (Private Cloud Compute).
//
// Build: swiftc -O -parse-as-library main.swift -o apple-model-test
// Run:   apple-model-test <label>     (label says how it was launched)

import Foundation
import FoundationModels

@Generable
enum EventType: String {
    case deposit
    case withdrawal
    case swap
    case yield
}

@Generable
struct Classification {
    @Guide(description: "One sentence: what the entity gave up, what it got back, and from whom")
    var reasoning: String
    @Guide(description: "The one event type that fits the transaction")
    var eventType: EventType
}

struct Case {
    let name: String
    let expected: EventType
    let text: String
}

let instructions = """
    You classify one Ethereum transaction for an accountant. Code has already \
    decoded it. Answer with exactly one event type:
    deposit: assets placed into a contract that gives a claim back;
    withdrawal: assets taken back from such a contract by giving up the claim;
    swap: one asset exchanged for a different asset at a market price;
    yield: income received from a position the entity holds, giving nothing up.
    Never compute or change amounts.
    """

let cases = [
    Case(
        name: "deposit into an unknown vault", expected: .deposit,
        text: "The entity called deposit(uint256) on contract 0x5e8f...c2a1, which it has no position in yet. Went out: 2.0 WETH to that contract. Came back: 1.98 fvWETH, newly minted by the same contract."),
    Case(
        name: "withdrawal from that vault", expected: .withdrawal,
        text: "The entity called redeem(uint256) on contract 0x5e8f...c2a1. Went out: 1.98 fvWETH, burned. Came back: 2.03 WETH from the same contract."),
    Case(
        name: "swap through an unknown router", expected: .swap,
        text: "The entity called execute(bytes) on contract 0x9a17...0b07. Went out: 1,500 USDC. Came back: 0.52 ETH. Nothing was minted in the transaction."),
    Case(
        name: "reward claim", expected: .yield,
        text: "The entity called claimRewards() on contract 0x5e8f...c2a1, where it holds 1.98 fvWETH. Went out: nothing. Came back: 0.004 WETH from that contract."),
]

func errorName(_ e: Error) -> String {
    if let l = e as? LanguageModelError {
        switch l {
        case .rateLimited: return "rate-limited"
        case .contextSizeExceeded: return "context-too-long"
        case .guardrailViolation: return "guardrail"
        case .refusal: return "refusal"
        case .timeout: return "timeout"
        default: return "model-error: \(l)"
        }
    }
    return "error: \(e)"
}

struct TimedOut: Error {}

/// One classification, given up after 60 seconds so a request the system
/// holds back shows as a timeout instead of hanging the test.
func classify(_ text: String, options: GenerationOptions) async -> (EventType?, String?, Double) {
    let start = Date()
    do {
        let t = try await withThrowingTaskGroup(of: EventType.self) { group in
            group.addTask {
                let session = LanguageModelSession(model: .default, instructions: instructions)
                let r = try await session.respond(to: text, generating: Classification.self, options: options)
                return r.content.eventType
            }
            group.addTask {
                try await Task.sleep(for: .seconds(60))
                throw TimedOut()
            }
            let first = try await group.next()!
            group.cancelAll()
            return first
        }
        return (t, nil, Date().timeIntervalSince(start))
    } catch is TimedOut {
        return (nil, "no answer within 60 s", Date().timeIntervalSince(start))
    } catch {
        return (nil, errorName(error), Date().timeIntervalSince(start))
    }
}

@main
struct AppleModelTest {
    static func main() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        let label = CommandLine.arguments.dropFirst().first ?? "unlabelled"
        let quick = CommandLine.arguments.contains("--quick")
        let os = ProcessInfo.processInfo.operatingSystemVersionString
        print("label: \(label)")
        print("os: \(os)")
        print("model: SystemLanguageModel.default (on-device)")
        switch SystemLanguageModel.default.availability {
        case .available:
            print("availability: available")
        case .unavailable(let reason):
            print("availability: unavailable (\(reason))")
            return
        }

        // Five sampled runs per case at a fixed temperature: confidence is how
        // many of the five agree.
        let sampled = GenerationOptions(samplingMode: .random(top: 40), temperature: 0.8)
        var correct = 0
        var errors: [String: Int] = [:]
        var times: [Double] = []
        for c in quick ? Array(cases.prefix(1)) : cases {
            var votes: [EventType: Int] = [:]
            for _ in 0..<5 {
                let (t, err, secs) = await classify(c.text, options: sampled)
                times.append(secs)
                if let t { votes[t, default: 0] += 1 }
                if let err { errors[err, default: 0] += 1 }
            }
            let top = votes.max { $0.value < $1.value }
            let answer = top?.key
            if answer == c.expected { correct += 1 }
            let tally = votes.map { "\($0.key.rawValue) \($0.value)" }.sorted().joined(separator: ", ")
            print("case: \(c.name) | expected \(c.expected.rawValue) | most likely \(answer?.rawValue ?? "none") | agreement \(top?.value ?? 0)/5 | votes: \(tally)")
        }

        // A burst of 20 back-to-back requests, to see whether Apple throttles
        // a process with no window.
        let greedy = GenerationOptions(samplingMode: .greedy)
        var burstOK = 0
        let burstStart = Date()
        for _ in 0..<(quick ? 3 : 20) {
            let (t, err, secs) = await classify(cases[0].text, options: greedy)
            times.append(secs)
            if t != nil { burstOK += 1 }
            if let err { errors[err, default: 0] += 1 }
        }
        let burstSecs = Date().timeIntervalSince(burstStart)

        let sorted = times.sorted()
        let median = sorted.isEmpty ? 0 : sorted[sorted.count / 2]
        print("cases right: \(correct) of \(cases.count)")
        print("burst: \(burstOK) of \(quick ? 3 : 20) answered in \(String(format: "%.1f", burstSecs)) s")
        print("median seconds per answer: \(String(format: "%.2f", median))")
        print("errors: \(errors.isEmpty ? "none" : errors.map { "\($0.key) \($0.value)" }.sorted().joined(separator: ", "))")
    }
}
