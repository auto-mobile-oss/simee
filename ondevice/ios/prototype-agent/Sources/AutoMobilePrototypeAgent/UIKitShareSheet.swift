#if canImport(UIKit) && canImport(SafariServices)
    import UIKit

    /// `share.open` on iOS (#4090): `UIActivityViewController` over the top view controller of the
    /// prototype's overlay window, or of the key window when the prototype is embedded in the app.
    @MainActor
    final class UIKitShareSheet: PrototypeShareSheet {
        /// How long the outcome may trail the sheet's own closing.
        private static let outcomeGrace: Duration = .seconds(1)
        /// How long the sheet has to come up.
        private static let startTimeout: Duration = .seconds(5)

        private var controller: ActivityController?
        private var waiting: CheckedContinuation<PrototypeShareOutcome, Never>?
        private var progress = PrototypeShareProgress()
        /// Set by a cancel that comes before the sheet is up, while its files are written.
        private var isCancelled = false

        func open(_ content: PrototypeShareContent) async -> PrototypeShareOutcome {
            guard !Task.isCancelled else { return .cancelled }
            isCancelled = false
            let sources = content.files
            guard let files = try? await Task.detached(operation: { try PrototypeShareFiles.write(sources) }).value
            else { return .failed }
            defer { files.remove() }
            guard !Task.isCancelled, !isCancelled else { return .cancelled }
            guard waiting == nil, let presenter = UIKitLinkOpener.topViewController() else { return .unavailable }
            progress = PrototypeShareProgress()
            let items = Self.items(content, files: files.urls) { [weak self] in self?.progress.pick() }
            guard !items.isEmpty else { return .failed }
            let controller = ActivityController(activityItems: items, applicationActivities: nil)
            // Saving to Photos without this key ends the app.
            if Bundle.main.object(forInfoDictionaryKey: "NSPhotoLibraryAddUsageDescription") == nil {
                controller.excludedActivityTypes = [.saveToCameraRoll]
            }
            // iPad shows a popover, which must have an anchor: the middle, with no arrow.
            if let popover = controller.popoverPresentationController {
                popover.sourceView = presenter.view
                popover.sourceRect = CGRect(
                    x: presenter.view.bounds.midX, y: presenter.view.bounds.midY, width: 0, height: 0
                )
                popover.permittedArrowDirections = []
            }
            return await present(controller, over: presenter)
        }

        func cancel() {
            isCancelled = true
            guard let controller else { return }
            controller.dismiss(animated: false)
            finish(controller, .cancelled)
        }

        private func present(
            _ controller: ActivityController,
            over presenter: UIViewController
        )
            async -> PrototypeShareOutcome
        {
            await withCheckedContinuation { continuation in
                waiting = continuation
                self.controller = controller
                controller.completionWithItemsHandler = { [weak self, weak controller] activity, completed, _, error in
                    guard let self, let controller, self.controller === controller else { return }
                    if let outcome = progress.end(
                        activity: activity?.rawValue, completed: completed, failed: error != nil
                    ) { finish(controller, outcome) }
                }
                controller.onDismissed = { [weak self, weak controller] in
                    guard let self, let controller, self.controller === controller else { return }
                    progress.close()
                    Task { @MainActor in
                        try? await Task.sleep(for: Self.outcomeGrace)
                        guard self.controller === controller, self.progress.isAbandoned else { return }
                        self.finish(controller, .cancelled)
                    }
                }
                presenter.present(controller, animated: true) { [weak self, weak controller] in
                    controller?.isUp = true
                    // Too late: the call already has its answer.
                    if let controller, self?.controller !== controller { controller.dismiss(animated: false) }
                }
                // UIKit refuses a presentation without saying so. `presentedViewController` can't tell:
                // on iOS 27 it isn't the sheet yet when `present` returns.
                Task { @MainActor in
                    try? await Task.sleep(for: Self.startTimeout)
                    if !controller.isUp { self.finish(controller, .unavailable) }
                }
            }
        }

        /// The first outcome of the sheet that is up counts; anything later is ignored.
        private func finish(_ controller: ActivityController, _ outcome: PrototypeShareOutcome) {
            guard self.controller === controller, let continuation = waiting else { return }
            self.controller = nil
            waiting = nil
            continuation.resume(returning: outcome)
        }

        private static func items(
            _ content: PrototypeShareContent,
            files: [URL],
            onPick: @escaping @MainActor () -> Void
        )
            -> [Any]
        {
            var items: [Any] = []
            if let text = content.text, !text.isEmpty { items.append(text) }
            if let link = content.url, !link.isEmpty { items.append(URL(string: link) ?? link) }
            items += content.images.compactMap { UIImage(data: $0) }
            items += files
            if let first = items.first {
                items[0] = FirstItem(value: first, subject: content.subject ?? "", onPick: onPick)
            }
            return items
        }
    }

    /// Reports its own dismissal: UIKit does not always call the completion handler for one.
    private final class ActivityController: UIActivityViewController {
        var onDismissed: (() -> Void)?
        /// UIKit has finished presenting it.
        var isUp = false

        override func viewDidDisappear(_ animated: Bool) {
            super.viewDidDisappear(animated)
            // An activity that covers the sheet hides it too, without dismissing it.
            if isBeingDismissed || presentingViewController == nil { onDismissed?() }
        }
    }

    /// The first item, as an item source: only one can carry the subject, which Mail reads, and hear
    /// that the user picked an activity, which is when the system asks for the item to give it.
    private final class FirstItem: NSObject, UIActivityItemSource {
        private let value: Any
        private let subject: String
        private let onPick: @MainActor () -> Void

        init(value: Any, subject: String, onPick: @escaping @MainActor () -> Void) {
            self.value = value
            self.subject = subject
            self.onPick = onPick
        }

        func activityViewControllerPlaceholderItem(_: UIActivityViewController) -> Any { value }

        func activityViewController(
            _: UIActivityViewController,
            itemForActivityType activity: UIActivity.ActivityType?
        )
            -> Any?
        {
            if activity != nil {
                let onPick = onPick
                // UIKit asks on the main thread, but the protocol doesn't promise it.
                if Thread.isMainThread { MainActor.assumeIsolated { onPick() } }
                else { Task { @MainActor in onPick() } }
            }
            return value
        }

        func activityViewController(
            _: UIActivityViewController,
            subjectForActivityType _: UIActivity.ActivityType?
        )
            -> String
        {
            subject
        }
    }
#endif
