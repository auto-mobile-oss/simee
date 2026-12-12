// The sample app behind docs/research/audio-camera.md "Driverless microphone input, per app": it
// starts a PlayAndRecord session, records 2 s from AVAudioEngine's input node through a tap, and
// reports what it heard: the RMS level, its dBFS and the tone frequency (zero crossings; null when
// the input is silent).
//
// Launch arguments:
//   -seconds N   record N seconds (default 2)
//   -voice 1     the session's mode is voiceChat, and the input node uses voice processing IO
// The result goes to stdout as one line, `MIC {...}`, and to <tmp>/mic.json.
import AVFoundation
import SwiftUI

final class Recorder: @unchecked Sendable {
    private let lock = NSLock()
    private var samples: [Float] = []
    private var rate: Double = 0

    func run(seconds: Double, voice: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playAndRecord, mode: voice ? .voiceChat : .default, options: [])
            try session.setActive(true)
        } catch {
            report(["error": "session: \(error)"])
            return
        }
        let engine = AVAudioEngine()
        let input = engine.inputNode
        if voice {
            do {
                try input.setVoiceProcessingEnabled(true)
            } catch {
                report(["error": "voice processing: \(error)"])
                return
            }
        }
        let format = input.outputFormat(forBus: 0)
        rate = format.sampleRate
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            guard let self, let data = buffer.floatChannelData else { return }
            let n = Int(buffer.frameLength)
            self.lock.lock()
            self.samples.append(contentsOf: UnsafeBufferPointer(start: data[0], count: n))
            self.lock.unlock()
        }
        do {
            try engine.start()
        } catch {
            report(["error": "engine: \(error)", "input_available": session.isInputAvailable])
            return
        }
        DispatchQueue.global().asyncAfter(deadline: .now() + seconds) {
            engine.stop()
            input.removeTap(onBus: 0)
            self.lock.lock()
            let s = self.samples
            self.lock.unlock()
            self.report(Recorder.measure(s, rate: self.rate, inputAvailable: session.isInputAvailable, voice: voice))
        }
    }

    static func measure(_ s: [Float], rate: Double, inputAvailable: Bool, voice: Bool) -> [String: Any] {
        guard !s.isEmpty else { return ["frames": 0, "sample_rate": rate, "error": "no samples"] }
        let rms = sqrt(s.reduce(0) { $0 + Double($1) * Double($1) } / Double(s.count))
        var crossings = 0
        for i in 1..<s.count where (s[i - 1] < 0) != (s[i] < 0) {
            crossings += 1
        }
        let seconds = Double(s.count) / rate
        let silent = rms < 1e-4
        return [
            "frames": s.count, "sample_rate": rate, "rms": rms,
            "dbfs": rms > 0 ? 20 * log10(rms) : -999,
            "hz": silent ? NSNull() : Double(crossings) / 2 / seconds as Any,
            "input_available": inputAvailable, "voice_processing": voice,
        ]
    }

    func report(_ result: [String: Any]) {
        let data = (try? JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])) ?? Data()
        let line = String(data: data, encoding: .utf8) ?? "{}"
        print("MIC \(line)")
        fflush(stdout)
        try? data.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("mic.json"))
    }
}

@main
struct MicSample: App {
    init() {
        let seconds = UserDefaults.standard.double(forKey: "seconds")
        Recorder().run(seconds: seconds > 0 ? seconds : 2, voice: UserDefaults.standard.bool(forKey: "voice"))
    }

    var body: some Scene {
        WindowGroup { Text("MicSample") }
    }
}
