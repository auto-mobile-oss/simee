import Foundation

/// One file handed to the share sheet.
struct PrototypeShareFile: Equatable, Sendable {
    let name: String
    let mimeType: String
    let data: Data
}

/// Everything one `share.open` hands to the share sheet.
struct PrototypeShareContent: Equatable, Sendable {
    var text: String?
    var url: String?
    var subject: String?
    var images: [Data] = []
    /// The declared files, then the contact as a vCard.
    var files: [PrototypeShareFile] = []
}

/// How a share sheet ended.
enum PrototypeShareOutcome: Equatable, Sendable {
    /// An activity ran to its end. `target` is its raw type, such as
    /// `com.apple.UIKit.activity.Message`, or a share extension's bundle id.
    case shared(target: String?)
    /// The sheet closed and nothing was shared.
    case cancelled
    /// No window could present a sheet.
    case unavailable
    /// The files could not be written, or the activity reported an error.
    case failed
}

/// What a share sheet's callbacks mean. On iPad the popover closes when the user picks an activity,
/// before the activity runs, so a sheet that closes is a cancel only when nothing was picked.
struct PrototypeShareProgress: Equatable, Sendable {
    private var picked = false
    private var closed = false

    /// The system asked for the items to give the activity the user picked.
    mutating func pick() { picked = true }

    mutating func close() { closed = true }

    /// The sheet closed with no activity running.
    var isAbandoned: Bool { closed && !picked }

    /// The completion handler ran. Nil when the user backed out of one activity and the sheet is still
    /// up for another.
    mutating func end(activity: String?, completed: Bool, failed: Bool) -> PrototypeShareOutcome? {
        if completed { return .shared(target: activity) }
        if failed { return .failed }
        picked = false
        return activity == nil || closed ? .cancelled : nil
    }
}

/// Presents one system share sheet and waits for it.
@MainActor
protocol PrototypeShareSheet: AnyObject {
    /// Returns once the sheet is gone. A caller that is already cancelled presents nothing.
    func open(_ content: PrototypeShareContent) async -> PrototypeShareOutcome
    /// Closes the sheet that is up; does nothing when there is none.
    func cancel()
}

/// Which call has the share sheet. UIKit shows one at a time, so every presentation shares it.
@MainActor
final class PrototypeShareSlot {
    static let shared = PrototypeShareSlot()
    fileprivate(set) var holder: UUID?

    init() {}
}

/// `share.open` (#4090). The call is `sensitive`: messages are fixed text or name an argument, never
/// its value, and nothing here logs.
@MainActor
final class PrototypeShareModule: PrototypePlatformModule {
    static let contactMimeType = "text/x-vcard"

    let name = "share"
    let capability = PrototypeAgentProtocol.shareCapability
    private let sheet: any PrototypeShareSheet
    private let slot: PrototypeShareSlot
    private var inFlight: UUID?
    /// The prototype's uploaded assets, read when a share starts.
    var assets: () -> (any PrototypeUploadAssetSource)? = { nil }

    init(sheet: any PrototypeShareSheet, slot: PrototypeShareSlot = .shared) {
        self.sheet = sheet
        self.slot = slot
    }

    /// Each presentation shares its own prototype's assets.
    func forPresentation() -> PrototypeShareModule { PrototypeShareModule(sheet: sheet, slot: slot) }

    var events: AsyncStream<PlatformEvent> { AsyncStream { $0.finish() } }
    var state: [String: JSONValue] { [:] }
    func availability() -> PlatformAvailability { .ready }

    func call(_ call: PlatformCall) async -> PlatformCallResult {
        guard call.call == "share.open" else { return .failure(.unsupported, "Unknown call") }
        if let invalid = PrototypePlatformDriver.invalidArguments(call) { return invalid }
        let source = assets()
        let inventory = Self.inventory(call.args, source)
        let payload: [String: JSONValue]
        switch PrototypeShare.resolveBoundShare(call.args, inputs: ["assets": inventory]) {
        case let .failure(error): return .failure(.invalidArgs, error.message)
        case let .resolved(resolved, _): payload = resolved
        }
        guard let content = Self.content(payload, source) else {
            return .failure(.platformError, "A shared asset could not be read")
        }
        guard slot.holder == nil else { return .failure(.tooManyInFlight, "A share sheet is already open") }
        guard !Task.isCancelled else { return cancelled }
        switch await present(content) {
        case let .shared(target):
            var inputs: [String: JSONValue] = ["assets": inventory, "outcome": .string("shared")]
            inputs["target"] = target.map(JSONValue.string)
            guard case let .resolved(_, summary) = PrototypeShare.resolveBoundShare(call.args, inputs: inputs)
            else { return .failure(.platformError, "The share sheet failed") }
            return .success(.object(summary))
        case .cancelled: return cancelled
        case .unavailable: return .failure(.unavailable, "The share sheet could not open")
        case .failed: return .failure(.platformError, "The share sheet failed")
        }
    }

    private var cancelled: PlatformCallResult {
        .failure(.cancelled, "The share sheet was closed without sharing")
    }

    private func present(_ content: PrototypeShareContent) async -> PrototypeShareOutcome {
        let id = UUID()
        slot.holder = id
        inFlight = id
        // Held until the sheet is really gone, a cancelled one included.
        defer {
            slot.holder = nil
            inFlight = nil
        }
        return await withTaskCancellationHandler {
            await sheet.open(content)
        } onCancel: {
            Task { @MainActor [weak self] in self?.cancel(id) }
        }
    }

    private func cancel(_ id: UUID) {
        guard inFlight == id else { return }
        sheet.cancel()
    }

    func stop() {
        if let inFlight { cancel(inFlight) }
    }

    /// The size of each asset the arguments name; one the prototype doesn't have is left out.
    private static func inventory(
        _ args: [String: JSONValue],
        _ source: (any PrototypeUploadAssetSource)?
    )
        -> JSONValue
    {
        func entries(_ name: String) -> [JSONValue] {
            if case let .array(values)? = args[name] { values } else { [] }
        }
        let named = entries("images") + entries("files").compactMap { $0.objectFields?["asset"] }
        var inventory: [String: JSONValue] = [:]
        for id in named.compactMap({ $0.stringValue ?? $0.objectFields?["asset"]?.stringValue }) {
            guard let data = source?.data(for: id) else { continue }
            inventory[id] = .object(["bytes": .number(Double(data.count))])
        }
        return .object(inventory)
    }

    private static func content(
        _ payload: [String: JSONValue],
        _ source: (any PrototypeUploadAssetSource)?
    )
        -> PrototypeShareContent?
    {
        var content = PrototypeShareContent(
            text: payload["text"]?.stringValue,
            url: payload["url"]?.stringValue,
            subject: payload["subject"]?.stringValue
        )
        if case let .array(images)? = payload["images"] {
            for image in images {
                guard let data = image.stringValue.flatMap({ source?.data(for: $0) }) else { return nil }
                content.images.append(data)
            }
        }
        if case let .array(files)? = payload["files"] {
            for file in files.map(\.objectFields) {
                guard let name = file?["name"]?.stringValue, let mimeType = file?["mimeType"]?.stringValue,
                      let data = file?["asset"]?.stringValue.flatMap({ source?.data(for: $0) })
                else { return nil }
                content.files.append(.init(name: name, mimeType: mimeType, data: data))
            }
        }
        if let vCard = payload["vCard"]?.stringValue {
            content.files.append(.init(
                name: "contact.vcf", mimeType: contactMimeType, data: Data(vCard.utf8)
            ))
        }
        return content
    }
}

/// The temporary copies of shared files: the share sheet names a file by its URL.
struct PrototypeShareFiles: Sendable {
    let directory: URL
    let urls: [URL]

    static func write(
        _ files: [PrototypeShareFile],
        under root: URL = FileManager.default.temporaryDirectory
    )
        throws -> PrototypeShareFiles
    {
        let directory = root.appendingPathComponent("prototype-share-" + UUID().uuidString, isDirectory: true)
        do {
            let urls = try files.enumerated().map { index, file in
                // A directory each: two files may have the same name, and the target shows that name.
                let parent = directory.appendingPathComponent(String(index), isDirectory: true)
                try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
                let url = parent.appendingPathComponent(file.name, isDirectory: false)
                try file.data.write(to: url)
                return url
            }
            return PrototypeShareFiles(directory: directory, urls: urls)
        } catch {
            try? FileManager.default.removeItem(at: directory)
            throw error
        }
    }

    func remove() { try? FileManager.default.removeItem(at: directory) }
}
