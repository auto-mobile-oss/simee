#if canImport(UIKit)
    import AVFoundation
    import AVKit
    import UIKit

    /// Plays uploaded video and audio with `AVPlayer`, from files only (#4078).
    @MainActor
    struct AVPlayerPrototypeVideoEngine: PrototypeVideoEngine {
        /// An app may keep a small window only with the `audio` background mode.
        var offersPictureInPicture = false
        var hasPictureInPicture: Bool { AVPictureInPictureController.isPictureInPictureSupported() }

        func makePlayer(_ listener: any PrototypeVideoPlayerListener) -> any PrototypeVideoPlayer {
            AVPrototypeVideoPlayer(listener, small: offersPictureInPicture && hasPictureInPicture)
        }
    }

    /// The view a player draws into. Its layer gives the player up on `close`, or when it goes.
    @MainActor
    final class PrototypeVideoSurfaceView: UIView {
        override static var layerClass: AnyClass { AVPlayerLayer.self }

        var playerLayer: AVPlayerLayer? { layer as? AVPlayerLayer }
    }

    @MainActor
    private final class AVPrototypeVideoPlayer: NSObject, PrototypeVideoPlayer {
        private let player = AVPlayer()
        private let listener: any PrototypeVideoPlayerListener
        private weak var surface: PrototypeVideoSurfaceView?
        private var observations: [NSKeyValueObservation] = []
        private var rate = 1.0
        private var loop = false
        private var wantsPlay = false
        private var ended = false
        private var failed = false
        private var released = false
        /// Where a seek still under way goes: `currentTime` says the old place until it is there.
        private var seeking: (id: Int, target: Int)?
        private var seeks = 0
        /// Whether the picture may go to the system's small window, and what takes it there from the surface.
        private let small: Bool
        private var window: AVPictureInPictureController?
        private var smallOnLeave = false
        fileprivate var restoring = false

        init(_ listener: any PrototypeVideoPlayerListener, small: Bool) {
            self.listener = listener
            self.small = small
            super.init()
            player.automaticallyWaitsToMinimizeStalling = false
            // The end is handled here, so that a loop never pauses.
            player.actionAtItemEnd = .none
        }

        var phase: PrototypeVideoPhase {
            if ended { return .ended }
            return player.currentItem?.status == .readyToPlay ? .ready : .loading
        }

        var playing: Bool { wantsPlay }

        var buffering: Bool {
            wantsPlay && phase == .ready && player.timeControlStatus == .waitingToPlayAtSpecifiedRate
        }

        var positionMs: Int { seeking?.target ?? Swift.max(0, Self.milliseconds(player.currentTime()) ?? 0) }

        var durationMs: Int { player.currentItem.flatMap { Self.milliseconds($0.duration) } ?? -1 }

        var aspect: Double? {
            guard let size = player.currentItem?.presentationSize, size.width > 0, size.height > 0 else { return nil }
            return size.width / size.height
        }

        func load(_ file: PrototypeMediaFile, startMs: Int) {
            // The stored file has no extension, which AVFoundation would tell the type by.
            let asset = AVURLAsset(url: file.url, options: [AVURLAssetOverrideMIMETypeKey: file.mimeType])
            let item = AVPlayerItem(asset: asset)
            observations = [
                item.observe(\.status) { [weak self] _, _ in Self.onMain { [weak self] in self?.itemChanged() } },
                item.observe(\.duration) { [weak self] _, _ in Self.onMain { [weak self] in self?.changed() } },
                item.observe(\.presentationSize) { [weak self] _, _ in Self.onMain { [weak self] in self?.changed() } },
                player
                    .observe(\.timeControlStatus) { [weak self] _, _ in Self.onMain { [weak self] in
                        self?.flowChanged()
                    } },
            ]
            let center = NotificationCenter.default
            center.addObserver(
                self, selector: #selector(reachedEnd), name: AVPlayerItem.didPlayToEndTimeNotification, object: item
            )
            center.addObserver(
                self, selector: #selector(stoppedShort), name: AVPlayerItem.failedToPlayToEndTimeNotification,
                object: item
            )
            player.replaceCurrentItem(with: item)
            if startMs > 0 { seek(startMs) }
        }

        func play() {
            wantsPlay = true
            player.playImmediately(atRate: Float(rate))
        }

        func pause() {
            wantsPlay = false
            player.pause()
        }

        func seek(_ positionMs: Int) {
            ended = false
            seeks += 1
            let id = seeks
            seeking = (id, positionMs)
            let time = CMTime(value: CMTimeValue(positionMs), timescale: 1000)
            // Exact: a frame a second away would make a spec's position and its picture disagree.
            player
                .seek(to: time, toleranceBefore: .zero, toleranceAfter: .zero) { [weak self] _ in
                    Self.onMain { [weak self] in self?.arrived(id) }
                }
        }

        func setRate(_ rate: Double) {
            self.rate = rate
            // What the small window's own play button uses.
            player.defaultRate = Float(rate)
            if wantsPlay { player.rate = Float(rate) }
        }

        func setVolume(_ volume: Double) {
            player.volume = Float(volume)
            player.isMuted = volume <= 0
        }

        func setLoop(_ loop: Bool) { self.loop = loop }

        func show(_ surface: AnyObject?) {
            guard !released else { return }
            let next = surface as? PrototypeVideoSurfaceView
            if self.surface !== next, self.surface?.playerLayer?.player === player {
                self.surface?.playerLayer?.player = nil
            }
            let moved = next != nil && self.surface !== next
            self.surface = next
            next?.playerLayer?.player = player
            if moved || next == nil { followSurface(next) }
            if moved, ended { drawLast() }
        }

        /// A small window belongs to one layer, so a new surface closes it and can open another.
        private func followSurface(_ surface: PrototypeVideoSurfaceView?) {
            guard small else { return }
            stopPictureInPicture()
            window = nil
            guard let layer = surface?.playerLayer else { return }
            // No other category may go on in the background. It also plays with the silent switch on.
            try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .moviePlayback)
            window = AVPictureInPictureController(playerLayer: layer)
            window?.delegate = self
            window?.canStartPictureInPictureAutomaticallyFromInline = smallOnLeave
        }

        func startPictureInPicture() -> Bool {
            guard let window, window.isPictureInPicturePossible else { return false }
            window.startPictureInPicture()
            return true
        }

        func stopPictureInPicture() {
            if window?.isPictureInPictureActive == true { window?.stopPictureInPicture() }
        }

        func followPictureInPicture(_ onLeave: Bool) {
            guard smallOnLeave != onLeave else { return }
            smallOnLeave = onLeave
            window?.canStartPictureInPictureAutomaticallyFromInline = onLeave
        }

        fileprivate func windowChanged(_ active: Bool) {
            guard !released else { return }
            listener.playerPictureInPicture(active, restoring: restoring)
            restoring = false
        }

        /// A new layer gets no picture from an item at its very end, so the item goes back to its last one.
        private func drawLast() {
            guard let end = player.currentItem?.duration, end.isNumeric else { return }
            // Not where it is already: a seek to there draws nothing.
            let steps = [CMTime(value: 1, timescale: 1000), CMTime(value: 2, timescale: 1000)]
            let last = steps.map { CMTimeMaximum(.zero, end - $0) }.first { $0 != player.currentTime() }
            if let last { player.seek(to: last, toleranceBefore: .zero, toleranceAfter: .zero) }
        }

        func close() {
            guard !released else { return }
            show(nil)
            released = true
            wantsPlay = false
            observations.forEach { $0.invalidate() }
            observations = []
            NotificationCenter.default.removeObserver(self)
            player.pause()
            // The item holds the decoder and the open file, and goes with this.
            player.replaceCurrentItem(with: nil)
        }

        private func changed() {
            guard !released else { return }
            listener.playerChanged()
        }

        private func itemChanged() {
            guard !released else { return }
            if player.currentItem?.status == .failed { fail(player.currentItem?.error) }
            else { listener.playerChanged() }
        }

        /// A pause nobody here asked for is the system's: a call came in, or another app took the sound. The
        /// small window has buttons of its own, so a start may be the person's.
        private func flowChanged() {
            guard !released else { return }
            if !wantsPlay, window?.isPictureInPictureActive == true, player.timeControlStatus != .paused {
                if ended { seek(0) }
                wantsPlay = true
            }
            if wantsPlay, player.timeControlStatus == .paused, phase == .ready { wantsPlay = false }
            listener.playerChanged()
        }

        private func arrived(_ id: Int) {
            guard !released, seeking?.id == id else { return }
            seeking = nil
            listener.playerChanged()
        }

        private func fail(_ error: (any Error)?) {
            guard !failed else { return }
            failed = true
            listener.playerFailed(Self.code(error), error?.localizedDescription ?? "the file can't be played")
        }

        private func finished() {
            guard !released, !ended else { return }
            if loop {
                seek(0)
                if wantsPlay { player.playImmediately(atRate: Float(rate)) }
                return
            }
            ended = true
            wantsPlay = false
            player.pause()
            listener.playerEnded()
        }

        // Notifications come on whatever thread posted them.
        @objc
        private nonisolated func reachedEnd(_: Notification) {
            Self.onMain { [weak self] in self?.finished() }
        }

        @objc
        private nonisolated func stoppedShort(_ notification: Notification) {
            let error = notification.userInfo?[AVPlayerItemFailedToPlayToEndTimeErrorKey] as? NSError
            Self.onMain { [weak self] in
                guard let self, !released else { return }
                fail(error)
            }
        }

        fileprivate nonisolated static func onMain(_ work: @escaping @MainActor @Sendable () -> Void) {
            Task { @MainActor in work() }
        }

        private static func milliseconds(_ time: CMTime) -> Int? {
            guard time.isNumeric else { return nil }
            return Int((time.seconds * 1000).rounded())
        }

        private static func code(_ error: (any Error)?) -> PrototypeMediaError {
            guard let error = error as NSError? else { return .decode }
            if error.domain == NSCocoaErrorDomain || error.domain == NSPOSIXErrorDomain { return .sourceNotFound }
            guard error.domain == AVFoundationErrorDomain else { return .decode }
            switch AVError.Code(rawValue: error.code) {
            case .fileFormatNotRecognized, .failedToParse, .fileTypeDoesNotSupportSampleReferences,
                 .formatUnsupported, .decoderNotFound:
                return .unsupportedFormat
            default: return .decode
            }
        }
    }

    extension AVPrototypeVideoPlayer: AVPictureInPictureControllerDelegate {
        nonisolated func pictureInPictureControllerDidStartPictureInPicture(_: AVPictureInPictureController) {
            Self.onMain { [weak self] in self?.windowChanged(true) }
        }

        nonisolated func pictureInPictureControllerDidStopPictureInPicture(_: AVPictureInPictureController) {
            Self.onMain { [weak self] in self?.windowChanged(false) }
        }

        nonisolated func pictureInPictureController(
            _: AVPictureInPictureController, failedToStartPictureInPictureWithError error: any Error
        ) {
            NSLog("Prototype picture-in-picture didn't start: %@", String(describing: error))
        }

        /// The page is still there under the window, so there is nothing to rebuild.
        nonisolated func pictureInPictureController(
            _: AVPictureInPictureController,
            restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping (Bool) -> Void
        ) {
            Self.onMain { [weak self] in self?.restoring = true }
            completionHandler(true)
        }
    }
#endif
