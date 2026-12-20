// DualBook's AI port, Apple side: a helper with no window that classifies
// decoded transactions with Apple's on-device model. Only the on-device model
// is used, never Apple's cloud model (Private Cloud Compute).
//
// It reads one request per line on standard input and writes one answer per
// line on standard output, both JSON. The engine writes the instructions, the
// case text and the list of answers (from the rules), so the helper holds no
// accounting: it runs the model `runs` times with fresh sessions at a fixed
// temperature, constrained by guided generation to the given answers, and
// reports every run. Confidence (agreement across the runs) and the code
// check are the engine's.
//
// Build from the repository root with sh scripts/build-classifier.sh
//
// Request:  {"id": "C001", "instructions": "...", "prompt": "...",
//            "answers": ["swap", ..., "unsure"], "runs": 5, "temperature": 0.8}
// Answer:   {"id": "C001", "model": "...", "runs": [{"answer": "swap",
//            "reason": "...", "error": null, "seconds": 1.9}, ...]}

import Foundation
import FoundationModels

struct Request: Decodable {
    let id: String
    let instructions: String
    let prompt: String
    let answers: [String]
    let runs: Int
    let temperature: Double
}

struct Run: Encodable {
    let answer: String?
    let reason: String?
    let error: String?
    let seconds: Double
}

struct Answer: Encodable {
    let id: String
    let model: String
    let runs: [Run]
}

struct TimedOut: Error {}

func errorName(_ e: Error) -> String {
    if e is TimedOut { return "no answer within 60 s" }
    // The same Swift compiler can build against either Foundation Models SDK.
    #if canImport(FoundationModels, _version: 2.0)
    if #available(macOS 27.0, *), let l = e as? LanguageModelError {
        switch l {
        case .rateLimited: return "rate-limited"
        case .contextSizeExceeded: return "context too long"
        case .guardrailViolation: return "guardrail"
        case .refusal: return "refusal"
        case .timeout: return "timeout"
        default: return "model error: \(l)"
        }
    }
    #endif
    if let l = e as? LanguageModelSession.GenerationError {
        switch l {
        case .rateLimited: return "rate-limited"
        case .exceededContextWindowSize: return "context too long"
        case .guardrailViolation: return "guardrail"
        case .refusal: return "refusal"
        default: return "model error: \(l)"
        }
    }
    return "error: \(e)"
}

/// The schema: a short reason, then one of the answers. The reason comes
/// first so the model states what moved before it picks.
func schema(_ answers: [String]) throws -> GenerationSchema {
    let choice = DynamicGenerationSchema(
        name: "Answer", description: "The one answer that fits the transaction", anyOf: answers)
    let root = DynamicGenerationSchema(
        name: "Classification",
        properties: [
            .init(
                name: "reason",
                description: "One sentence: what the wallet gave, what it got, and from what kind of contract",
                schema: DynamicGenerationSchema(type: String.self)),
            .init(name: "answer", schema: DynamicGenerationSchema(referenceTo: "Answer")),
        ])
    return try GenerationSchema(root: root, dependencies: [choice])
}

func once(_ r: Request, _ s: GenerationSchema) async -> Run {
    let start = Date()
    #if canImport(FoundationModels, _version: 2.0)
    let options = GenerationOptions(samplingMode: .random(top: 40), temperature: r.temperature)
    #else
    let options = GenerationOptions(sampling: .random(top: 40), temperature: r.temperature)
    #endif
    do {
        let (answer, reason) = try await withThrowingTaskGroup(of: (String, String).self) { group in
            group.addTask {
                let session = LanguageModelSession(model: .default, instructions: r.instructions)
                let out = try await session.respond(to: r.prompt, schema: s, options: options)
                let a = try out.content.value(String.self, forProperty: "answer")
                let why = (try? out.content.value(String.self, forProperty: "reason")) ?? ""
                return (a, why)
            }
            group.addTask {
                try await Task.sleep(for: .seconds(60))
                throw TimedOut()
            }
            let first = try await group.next()!
            group.cancelAll()
            return first
        }
        return Run(answer: answer, reason: reason, error: nil, seconds: Date().timeIntervalSince(start))
    } catch {
        return Run(answer: nil, reason: nil, error: errorName(error), seconds: Date().timeIntervalSince(start))
    }
}

@main
struct Classifier {
    static func main() async {
        setvbuf(stdout, nil, _IOLBF, 0)
        let model = "Apple on-device model (SystemLanguageModel.default), macOS "
            + ProcessInfo.processInfo.operatingSystemVersionString
        let unavailable: String? = {
            switch SystemLanguageModel.default.availability {
            case .available: return nil
            case .unavailable(let reason): return "model unavailable: \(reason)"
            }
        }()
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        while let line = readLine(strippingNewline: true) {
            if line.trimmingCharacters(in: .whitespaces).isEmpty { continue }
            guard let data = line.data(using: .utf8),
                let r = try? JSONDecoder().decode(Request.self, from: data)
            else {
                print(#"{"id":"","model":"","runs":[{"answer":null,"error":"unreadable request","seconds":0}]}"#)
                continue
            }
            var runs: [Run] = []
            if let unavailable {
                runs = [Run(answer: nil, reason: nil, error: unavailable, seconds: 0)]
            } else {
                do {
                    let s = try schema(r.answers)
                    for _ in 0..<max(1, r.runs) {
                        runs.append(await once(r, s))
                    }
                } catch {
                    runs = [Run(answer: nil, reason: nil, error: "schema: \(error)", seconds: 0)]
                }
            }
            let out = Answer(id: r.id, model: model, runs: runs)
            if let d = try? encoder.encode(out), let text = String(data: d, encoding: .utf8) {
                print(text)
            }
        }
    }
}
