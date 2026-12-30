#if os(iOS)
    import AVFoundation

    /// Records mono AAC in an MPEG-4 file with `AVAudioRecorder`. The app's audio session goes back to
    /// the category it had when the microphone closes.
    @MainActor
    final class AVAudioPrototypeRecorder: NSObject, PrototypeVoiceRecorder {
        private struct Refused: LocalizedError {
            var errorDescription: String? { "the system refused to record" }
        }

        private var recorder: AVAudioRecorder?
        private var ended: (@MainActor (Bool) -> Void)?
        private var category: (AVAudioSession.Category, AVAudioSession.Mode, AVAudioSession.CategoryOptions)?

        func authorize() async -> Bool { await AVAudioApplication.requestRecordPermission() }

        func start(_ file: URL, ended: @escaping @MainActor (Bool) -> Void) throws {
            let session = AVAudioSession.sharedInstance()
            category = (session.category, session.mode, session.categoryOptions)
            try session.setCategory(.playAndRecord, mode: .default, options: [.defaultToSpeaker, .mixWithOthers])
            try session.setActive(true)
            let recorder = try AVAudioRecorder(url: file, settings: [
                AVFormatIDKey: kAudioFormatMPEG4AAC,
                AVSampleRateKey: 44100.0,
                AVNumberOfChannelsKey: 1,
                AVEncoderBitRateKey: 96000,
            ])
            recorder.delegate = self
            recorder.isMeteringEnabled = true
            self.recorder = recorder
            guard recorder.record() else { throw Refused() }
            self.ended = ended
            NotificationCenter.default.addObserver(
                self, selector: #selector(interrupted(_:)), name: AVAudioSession.interruptionNotification, object: nil
            )
        }

        func level() -> Double {
            guard let recorder else { return 0 }
            recorder.updateMeters()
            // Decibels below full scale: 0 is the loudest, -160 silence.
            return pow(10, Double(recorder.peakPower(forChannel: 0)) / 20)
        }

        func finish() -> Bool {
            guard let recorder else { return false }
            let heard = recorder.currentTime > 0
            recorder.stop()
            return heard
        }

        func close() {
            NotificationCenter.default.removeObserver(
                self, name: AVAudioSession.interruptionNotification, object: nil
            )
            ended = nil
            recorder?.delegate = nil
            recorder?.stop()
            recorder = nil
            guard let (name, mode, options) = category else { return }
            category = nil
            let session = AVAudioSession.sharedInstance()
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
            try? session.setCategory(name, mode: mode, options: options)
        }

        /// A call or an alarm took the microphone: what there is so far stays.
        @objc
        private func interrupted(_ notification: Notification) {
            let type = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            if type == AVAudioSession.InterruptionType.began.rawValue { ended?(true) }
        }
    }

    extension AVAudioPrototypeRecorder: AVAudioRecorderDelegate {
        nonisolated func audioRecorderEncodeErrorDidOccur(_ recorder: AVAudioRecorder, error _: (any Error)?) {
            let failed = ObjectIdentifier(recorder)
            Task { @MainActor in
                if self.recorder.map(ObjectIdentifier.init) == failed { self.ended?(false) }
            }
        }
    }
#endif
