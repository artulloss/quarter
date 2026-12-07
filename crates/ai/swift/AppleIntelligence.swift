// Apple Intelligence (the on-device Foundation Models framework) behind a
// tiny C interface for `src/apple.rs`. Built into a static library by
// `build.rs`.
//
// The app supports macOS 13, so FoundationModels is weakly linked (every
// symbol it provides is macOS 26+, which makes the linker load it weakly) and
// each use is behind `#available`.
//
// Calls block: Rust calls them from a background thread, and the async model
// call runs in a detached task while that thread waits on a semaphore.

import Foundation

#if canImport(FoundationModels)
import FoundationModels
#endif

// Status codes shared with `src/apple.rs`.
private let OK: Int32 = 0
private let UNAVAILABLE: Int32 = 1
private let REJECTED: Int32 = 2
private let BUSY: Int32 = 3
private let FAILED: Int32 = 4
/// The answer is text that should hold JSON: the schema couldn't be used for
/// guided generation, so it was described in the prompt instead.
private let OK_TEXT_JSON: Int32 = 5

// Availability codes shared with `src/apple.rs`.
private let AVAILABLE: Int32 = 0
private let OS_TOO_OLD: Int32 = 1
private let DEVICE_NOT_ELIGIBLE: Int32 = 2
private let NOT_ENABLED: Int32 = 3
private let MODEL_NOT_READY: Int32 = 4
private let UNKNOWN: Int32 = 5

@_cdecl("quarter_apple_ai_availability")
public func quarterAppleAiAvailability() -> Int32 {
    #if canImport(FoundationModels)
    if #available(macOS 26.0, *) {
        switch SystemLanguageModel.default.availability {
        case .available: return AVAILABLE
        case .unavailable(.deviceNotEligible): return DEVICE_NOT_ELIGIBLE
        case .unavailable(.appleIntelligenceNotEnabled): return NOT_ENABLED
        case .unavailable(.modelNotReady): return MODEL_NOT_READY
        case .unavailable: return UNKNOWN
        }
    }
    #endif
    return OS_TOO_OLD
}

/// Runs one request. `schema` is a JSON schema (may be null). On return
/// `*out` holds the answer (or an error message for a non-zero status); free
/// it with `quarter_apple_ai_free`.
@_cdecl("quarter_apple_ai_complete")
public func quarterAppleAiComplete(
    _ instructions: UnsafePointer<CChar>,
    _ prompt: UnsafePointer<CChar>,
    _ schema: UnsafePointer<CChar>?,
    _ out: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>
) -> Int32 {
    let instructions = String(cString: instructions)
    let prompt = String(cString: prompt)
    let schema = schema.map { String(cString: $0) }
    var result: (Int32, String) = (UNAVAILABLE, "Apple Intelligence needs macOS 26 or later")
    #if canImport(FoundationModels)
    if #available(macOS 26.0, *) {
        let box = ResultBox()
        let done = DispatchSemaphore(value: 0)
        Task.detached {
            box.value = await respond(instructions: instructions, prompt: prompt, schema: schema)
            done.signal()
        }
        done.wait()
        result = box.value
    }
    #endif
    out.pointee = strdup(result.1)
    return result.0
}

@_cdecl("quarter_apple_ai_free")
public func quarterAppleAiFree(_ text: UnsafeMutablePointer<CChar>?) {
    free(text)
}

private final class ResultBox: @unchecked Sendable {
    var value: (Int32, String) = (FAILED, "no answer")
}

#if canImport(FoundationModels)
@available(macOS 26.0, *)
private func respond(instructions: String, prompt: String, schema: String?) async -> (Int32, String) {
    // Guided generation when the schema maps onto what the framework can
    // enforce; otherwise ask for JSON in words and let the caller parse it.
    if let schema, let generation = generationSchema(from: schema) {
        let session = LanguageModelSession(instructions: instructions)
        do {
            let response = try await session.respond(to: prompt, schema: generation)
            return (OK, response.content.jsonString)
        } catch let error as LanguageModelSession.GenerationError {
            switch error {
            case .unsupportedGuide, .decodingFailure: break  // fall through to text
            default: return describe(error)
            }
        } catch {
            return (FAILED, error.localizedDescription)
        }
    }
    var text = instructions
    if let schema {
        text += "\n\nAnswer with only a JSON object that follows this JSON schema:\n\(schema)"
    }
    let session = LanguageModelSession(instructions: text)
    do {
        let response = try await session.respond(to: prompt)
        return (schema == nil ? OK : OK_TEXT_JSON, response.content)
    } catch let error as LanguageModelSession.GenerationError {
        return describe(error)
    } catch {
        return (FAILED, error.localizedDescription)
    }
}

@available(macOS 26.0, *)
private func describe(_ error: LanguageModelSession.GenerationError) -> (Int32, String) {
    switch error {
    case .exceededContextWindowSize:
        return (REJECTED, "Too much text for Apple Intelligence's on-device model. Try less text, or another AI provider")
    case .assetsUnavailable:
        return (UNAVAILABLE, "Apple Intelligence's model isn't ready yet. Try again in a moment")
    case .guardrailViolation:
        return (REJECTED, "Apple Intelligence declined this request (safety guardrails)")
    case .unsupportedLanguageOrLocale:
        return (REJECTED, "Apple Intelligence doesn't support this language yet")
    case .refusal:
        return (REJECTED, "Apple Intelligence declined to answer")
    case .rateLimited, .concurrentRequests:
        return (BUSY, "Apple Intelligence is busy. Try again in a moment")
    default:
        return (FAILED, error.localizedDescription)
    }
}

/// Translates the JSON schemas the app writes (OpenAI's strict subset:
/// objects, arrays, strings with enums, numbers, booleans, `[type, "null"]`
/// for optional values) into a dynamic generation schema. `nil` when the
/// schema uses anything else.
@available(macOS 26.0, *)
private func generationSchema(from json: String) -> GenerationSchema? {
    guard let data = json.data(using: .utf8),
          let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
    else { return nil }
    var counter = 0
    guard let dynamic = dynamicSchema(root, name: "Answer", counter: &counter) else { return nil }
    return try? GenerationSchema(root: dynamic, dependencies: [])
}

@available(macOS 26.0, *)
private func dynamicSchema(_ node: [String: Any], name: String, counter: inout Int) -> DynamicGenerationSchema? {
    var type = node["type"] as? String
    if let types = node["type"] as? [String] {
        type = types.first { $0 != "null" }
    }
    let description = node["description"] as? String
    switch type {
    case "object":
        let properties = node["properties"] as? [String: Any] ?? [:]
        let required = Set(node["required"] as? [String] ?? [])
        var props: [DynamicGenerationSchema.Property] = []
        // Parsed JSON objects are unordered: sort keys for a stable schema.
        for key in properties.keys.sorted() {
            guard let child = properties[key] as? [String: Any] else { return nil }
            counter += 1
            guard let schema = dynamicSchema(child, name: "\(name)_\(key)_\(counter)", counter: &counter) else {
                return nil
            }
            props.append(.init(
                name: key,
                description: child["description"] as? String,
                schema: schema,
                isOptional: !required.contains(key) || isNullable(child)
            ))
        }
        return DynamicGenerationSchema(name: name, description: description, properties: props)
    case "array":
        guard let items = node["items"] as? [String: Any] else { return nil }
        counter += 1
        guard let item = dynamicSchema(items, name: "\(name)_item_\(counter)", counter: &counter) else {
            return nil
        }
        return DynamicGenerationSchema(arrayOf: item)
    case "string":
        if let choices = node["enum"] as? [String] {
            return DynamicGenerationSchema(name: name, description: description, anyOf: choices)
        }
        return DynamicGenerationSchema(type: String.self)
    case "integer":
        return DynamicGenerationSchema(type: Int.self)
    case "number":
        return DynamicGenerationSchema(type: Double.self)
    case "boolean":
        return DynamicGenerationSchema(type: Bool.self)
    default:
        return nil
    }
}

private func isNullable(_ node: [String: Any]) -> Bool {
    (node["type"] as? [String])?.contains("null") ?? false
}
#endif
