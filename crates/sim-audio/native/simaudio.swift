// simee host audio helper (built on demand by sim-audio; public Core Audio only). `devices` runs on
// any macOS; `tap` needs 14.2 and answers an error naming it before then.
//
//   simaudio devices
//       JSON: every host audio device (id, uid, name, input/output channels).
//   simaudio tap --launchd <pid> [--out file.wav] [--mute]
//       Taps the audio output of every process descending from the given launchd_sim (one simulated
//       device), following clients as they start and stop. --mute keeps the device silent on the
//       host while capturing (a per-device null sink). Runs until stdin closes or SIGTERM, then
//       writes a 16-bit stereo WAV (when --out is given) and prints JSON stats.
//   simaudio tap --launchd <pid> --stream [--mute]
//       The same tap for a recording (#1057): waits for the device's first audio client for as long
//       as it runs, prints the started line (with the host timebase), then streams every buffer as
//       a binary record on stdout: host ticks of its first sample (u64 LE, the IO proc's input
//       AudioTimeStamp.mHostTime), frames (u32 LE), flags (u32 LE: 1 = the tap was rebuilt before
//       it, 2 = the end, 4 = a rebuild began), the sample rate of its tap (u32 LE: a rebuilt tap
//       may run at another), then frames x 2 s16le samples. A rebuild-began record (#3144) has no
//       samples and carries the host time the running tap was stopped for a rebuild, after every
//       buffer of that tap: until the next buffer (flagged 1) the device's audio is unknown. Ends
//       with an end record and the stats line.
import CoreAudio
import Foundation

let sys = AudioObjectID(kAudioObjectSystemObject)

func addr(_ sel: AudioObjectPropertySelector, _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: sel, mScope: scope, mElement: kAudioObjectPropertyElementMain)
}
func prop<T: Numeric>(_ obj: AudioObjectID, _ sel: AudioObjectPropertySelector, _ def: T, _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> T {
    var a = addr(sel, scope)
    var v = def
    var size = UInt32(MemoryLayout<T>.size)
    let st = withUnsafeMutablePointer(to: &v) { AudioObjectGetPropertyData(obj, &a, 0, nil, &size, $0) }
    return st == 0 ? v : def
}
func ids(_ obj: AudioObjectID, _ sel: AudioObjectPropertySelector) -> [AudioObjectID] {
    var a = addr(sel)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(obj, &a, 0, nil, &size) == 0, size > 0 else { return [] }
    var arr = [AudioObjectID](repeating: 0, count: Int(size) / 4)
    guard AudioObjectGetPropertyData(obj, &a, 0, nil, &size, &arr) == 0 else { return [] }
    return arr
}
func str(_ obj: AudioObjectID, _ sel: AudioObjectPropertySelector) -> String {
    var a = addr(sel)
    var cf: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(obj, &a, 0, nil, &size, &cf) == 0, let s = cf else { return "" }
    return s.takeRetainedValue() as String
}
func channels(_ dev: AudioObjectID, _ scope: AudioObjectPropertyScope) -> Int {
    var a = addr(kAudioDevicePropertyStreamConfiguration, scope)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(dev, &a, 0, nil, &size) == 0, size > 0 else { return 0 }
    let buf = UnsafeMutableRawPointer.allocate(byteCount: Int(size), alignment: 16)
    defer { buf.deallocate() }
    guard AudioObjectGetPropertyData(dev, &a, 0, nil, &size, buf) == 0 else { return 0 }
    return UnsafeMutableAudioBufferListPointer(buf.assumingMemoryBound(to: AudioBufferList.self)).reduce(0) { $0 + Int($1.mNumberChannels) }
}
func json(_ v: Any) {
    if let d = try? JSONSerialization.data(withJSONObject: v, options: [.sortedKeys]) { print(String(decoding: d, as: UTF8.self)) }
}
func fail(_ msg: String) -> Never {
    json(["error": msg])
    exit(1)
}

func parent(_ pid: pid_t) -> pid_t {
    var info = proc_bsdinfo()
    let n = proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, Int32(MemoryLayout<proc_bsdinfo>.size))
    return n == Int32(MemoryLayout<proc_bsdinfo>.size) ? pid_t(info.pbi_ppid) : 0
}
/// Core Audio process objects whose process descends from `root`.
func deviceClients(root: pid_t) -> [AudioObjectID] {
    ids(sys, kAudioHardwarePropertyProcessObjectList).filter { obj in
        var pid: pid_t = prop(obj, kAudioProcessPropertyPID, -1)
        for _ in 0 ..< 64 where pid > 1 {
            if pid == root { return true }
            pid = parent(pid)
        }
        return false
    }
}

func devices() {
    json(ids(sys, kAudioHardwarePropertyDevices).map { d in
        ["id": Int(d), "uid": str(d, kAudioDevicePropertyDeviceUID), "name": str(d, kAudioObjectPropertyName),
         "input_channels": channels(d, kAudioObjectPropertyScopeInput), "output_channels": channels(d, kAudioObjectPropertyScopeOutput)] as [String: Any]
    })
}

let flagRebuilt: UInt32 = 1, flagEnd: UInt32 = 2, flagRebuilding: UInt32 = 4

final class Capture: @unchecked Sendable {
    let lock = NSLock()
    var pcm = Data()
    var frames = 0, sumSq = 0.0, peak: Float = 0
    let keep: Bool
    /// Stream mode: records waiting for the writer thread (the IO proc never writes to the pipe).
    let stream: Bool
    var pending = Data()
    var rebuilt = false
    var stopWriting = false
    init(keep: Bool, stream: Bool) { self.keep = keep; self.stream = stream }
    func add(_ list: UnsafeMutableAudioBufferListPointer, hostTime: UInt64, rate: Int) {
        lock.lock(); defer { lock.unlock() }
        // The tap aggregate delivers interleaved stereo float32 in one buffer.
        for b in list {
            guard let d = b.mData else { continue }
            let f = d.assumingMemoryBound(to: Float.self)
            let count = Int(b.mDataByteSize) / 4
            let channels = max(1, Int(b.mNumberChannels))
            let n = count / channels
            frames += n
            if stream {
                appendRecord(hostTime: hostTime, frames: n, flags: rebuilt ? flagRebuilt : 0, rate: rate)
                rebuilt = false
            }
            for i in 0 ..< count {
                let v = max(-1, min(1, f[i]))
                sumSq += Double(v * v)
                peak = max(peak, abs(v))
                guard keep || stream else { continue }
                var s = Int16(v * 32767).littleEndian
                if !stream {
                    withUnsafeBytes(of: &s) { pcm.append(contentsOf: $0) }
                    continue
                }
                // A record is stereo: a mono buffer doubles, channels past two are left out.
                if channels > 2 && i % channels >= 2 { continue }
                for _ in 0 ..< (channels == 1 ? 2 : 1) {
                    withUnsafeBytes(of: &s) { pending.append(contentsOf: $0) }
                }
            }
        }
    }
    func appendRecord(hostTime: UInt64, frames: Int, flags: UInt32, rate: Int) {
        var t = hostTime.littleEndian, n = UInt32(frames).littleEndian, fl = flags.littleEndian, r = UInt32(rate).littleEndian
        withUnsafeBytes(of: &t) { pending.append(contentsOf: $0) }
        withUnsafeBytes(of: &n) { pending.append(contentsOf: $0) }
        withUnsafeBytes(of: &fl) { pending.append(contentsOf: $0) }
        withUnsafeBytes(of: &r) { pending.append(contentsOf: $0) }
    }
    /// Takes what is waiting to be written.
    func drain() -> Data {
        lock.lock(); defer { lock.unlock() }
        let out = pending
        pending = Data()
        return out
    }
}

func wav(_ pcm: Data, rate: Int, channels: Int) -> Data {
    var d = Data()
    func u32(_ v: UInt32) { var x = v.littleEndian; withUnsafeBytes(of: &x) { d.append(contentsOf: $0) } }
    func u16(_ v: UInt16) { var x = v.littleEndian; withUnsafeBytes(of: &x) { d.append(contentsOf: $0) } }
    d.append(contentsOf: Array("RIFF".utf8)); u32(UInt32(36 + pcm.count)); d.append(contentsOf: Array("WAVE".utf8))
    d.append(contentsOf: Array("fmt ".utf8)); u32(16); u16(1); u16(UInt16(channels)); u32(UInt32(rate))
    u32(UInt32(rate * channels * 2)); u16(UInt16(channels * 2)); u16(16)
    d.append(contentsOf: Array("data".utf8)); u32(UInt32(pcm.count)); d.append(pcm)
    return d
}

/// The Core Audio process tap (`AudioHardwareCreateProcessTap`) is macOS 14.2+.
@available(macOS 14.2, *)
func tap(root: pid_t, out: String?, mute: Bool, stream: Bool) {
    // Stop on stdin EOF or SIGTERM.
    let stop = DispatchSemaphore(value: 0)
    signal(SIGTERM, SIG_IGN)
    let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global())
    term.setEventHandler { stop.signal() }
    term.resume()
    Thread.detachNewThread {
        while FileHandle.standardInput.availableData.count > 0 {}
        stop.signal()
    }
    // A tap needs at least one process; wait until the device has an audio client. A recording
    // waits for as long as it runs: its audio starts at the first buffer, whose time says so.
    var clients = deviceClients(root: root)
    let started = Date()
    while clients.isEmpty {
        if stream {
            if stop.wait(timeout: .now() + 0.2) == .success {
                json(["started": false])
                fflush(stdout)
                var end = Data(count: 20)
                end[12] = UInt8(flagEnd)
                FileHandle.standardOutput.write(end)
                json(["frames": 0, "sample_rate": 0, "duration_ms": 0, "rms": 0.0, "peak": 0.0, "dbfs": -160])
                return
            }
        } else {
            if Date().timeIntervalSince(started) > 30 { fail("no audio clients in the device within 30s (is it booted?)") }
            Thread.sleep(forTimeInterval: 0.2)
        }
        clients = deviceClients(root: root)
    }
    let capture = Capture(keep: out != nil, stream: stream)
    /// One tap + private aggregate + IO proc over `procs`. A running tap's process list can't be
    /// changed (kAudioDevicePermissionsError), so a change of clients rebuilds all three.
    final class Session {
        var tap = AudioObjectID(0), agg = AudioObjectID(0)
        var proc: AudioDeviceIOProcID?
        var rate = 48000
        func stop() {
            if agg != 0 { AudioDeviceStop(agg, proc) }
            if let proc, agg != 0 { AudioDeviceDestroyIOProcID(agg, proc) }
            if agg != 0 { AudioHardwareDestroyAggregateDevice(agg) }
            if tap != 0 { AudioHardwareDestroyProcessTap(tap) }
            tap = 0; agg = 0; proc = nil
        }
    }
    func start(_ procs: [AudioObjectID]) -> Session? {
        let desc = CATapDescription(stereoMixdownOfProcesses: procs)
        desc.name = "simee device tap"
        desc.isPrivate = true
        desc.muteBehavior = mute ? .muted : .unmuted
        let s = Session()
        guard AudioHardwareCreateProcessTap(desc, &s.tap) == 0 else { return nil }
        let agg: [String: Any] = [
            kAudioAggregateDeviceNameKey: "simee device tap", kAudioAggregateDeviceUIDKey: "simee-tap-\(UUID().uuidString)",
            kAudioAggregateDeviceIsPrivateKey: true, kAudioAggregateDeviceTapAutoStartKey: true,
            kAudioAggregateDeviceTapListKey: [[kAudioSubTapUIDKey: str(s.tap, kAudioTapPropertyUID), kAudioSubTapDriftCompensationKey: true]],
        ]
        guard AudioHardwareCreateAggregateDevice(agg as CFDictionary, &s.agg) == 0 else { s.stop(); return nil }
        s.rate = Int(prop(s.agg, kAudioDevicePropertyNominalSampleRate, Float64(48000)))
        // The input time is the buffer's first sample (mHostTime valid on every buffer, 32 ms
        // before the callback runs on Apple silicon): a recording stamps it, never the callback.
        let rate = s.rate
        AudioDeviceCreateIOProcIDWithBlock(&s.proc, s.agg, nil) { _, input, inputTime, _, _ in
            capture.add(UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input)), hostTime: inputTime.pointee.mHostTime, rate: rate)
        }
        AudioDeviceStart(s.agg, s.proc)
        return s
    }
    guard var session = start(clients) else { fail("could not create a process tap (System Audio Recording permission?)") }
    let rate = session.rate
    if stream {
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        json(["started": true, "sample_rate": rate, "clients": clients.count, "stream": true, "channels": 2,
              "timebase_numer": Int(tb.numer), "timebase_denom": Int(tb.denom)])
    } else {
        json(["started": true, "sample_rate": rate, "clients": clients.count])
    }
    fflush(stdout)
    // Stream mode: a writer thread empties the records every 20 ms, so the IO proc never blocks
    // on the pipe.
    let writerDone = DispatchSemaphore(value: 0)
    if stream {
        Thread.detachNewThread {
            while true {
                capture.lock.lock(); let last = capture.stopWriting; capture.lock.unlock()
                let data = capture.drain()
                if !data.isEmpty { FileHandle.standardOutput.write(data) }
                if last { break }
                Thread.sleep(forTimeInterval: 0.02)
            }
            writerDone.signal()
        }
    }

    // Meanwhile follow the device's audio clients.
    var current = Set(clients)
    // Whether a tap is running: a rebuild that fails leaves none, and the next tick tries again
    // (even when the clients went back to the set the stopped tap had).
    var live = true
    while stop.wait(timeout: .now() + 0.5) == .timedOut {
        let now = Set(deviceClients(root: root))
        guard !now.isEmpty, now != current || !live else { continue }
        // A running tap's stop is marked once (a retry of a failed rebuild has none to stop), after
        // its last buffer: the time until the rebuilt tap's first buffer is unknown, not quiet.
        let stoppedAt = mach_absolute_time()
        session.stop()
        if stream && live {
            capture.lock.lock(); capture.appendRecord(hostTime: stoppedAt, frames: 0, flags: flagRebuilding, rate: 0); capture.lock.unlock()
        }
        live = false
        // Set before the new tap starts, so its first buffer carries it.
        capture.lock.lock(); capture.rebuilt = true; capture.lock.unlock()
        guard let next = start(Array(now)) else { continue }
        session = next
        current = now
        live = true
        // Stdout is the binary stream in stream mode: the debug line goes to stderr there.
        if ProcessInfo.processInfo.environment["SIMAUDIO_DEBUG"] != nil {
            if stream {
                FileHandle.standardError.write(Data("{\"retap\":\(now.count)}\n".utf8))
            } else {
                json(["retap": now.count])
            }
        }
    }
    session.stop()
    if stream {
        capture.lock.lock(); capture.stopWriting = true; capture.lock.unlock()
        writerDone.wait()
        capture.lock.lock(); capture.appendRecord(hostTime: 0, frames: 0, flags: flagEnd, rate: 0); capture.lock.unlock()
        FileHandle.standardOutput.write(capture.drain())
    }
    capture.lock.lock()
    let samples = capture.frames * 2
    let rms = samples > 0 ? sqrt(capture.sumSq / Double(samples)) : 0
    var result: [String: Any] = ["frames": capture.frames, "sample_rate": rate, "duration_ms": capture.frames * 1000 / max(1, rate),
                                 "rms": rms, "peak": Double(capture.peak), "dbfs": rms > 0 ? 20 * log10(rms) : -160]
    if let out {
        do {
            try wav(capture.pcm, rate: rate, channels: 2).write(to: URL(fileURLWithPath: out))
            result["path"] = out
        } catch {
            result["error"] = "write \(out): \(error.localizedDescription)"
        }
    }
    capture.lock.unlock()
    json(result)
}

setlinebuf(stdout)
let a = CommandLine.arguments
switch a.count > 1 ? a[1] : "" {
case "devices": devices()
case "tap":
    var root: pid_t = 0, out: String?, mute = false, stream = false
    var i = 2
    while i < a.count {
        switch a[i] {
        case "--launchd": i += 1; root = pid_t(a[i]) ?? 0
        case "--out": i += 1; out = a[i]
        case "--mute": mute = true
        case "--stream": stream = true
        default: fail("unknown argument \(a[i])")
        }
        i += 1
    }
    guard root > 1 else { fail("--launchd <pid> is required") }
    if stream && out != nil { fail("--stream and --out are separate modes") }
    if #available(macOS 14.2, *) {
        tap(root: root, out: out, mute: mute, stream: stream)
    } else {
        let v = ProcessInfo.processInfo.operatingSystemVersion
        fail("audio capture needs macOS 14.2 or later (a Core Audio process tap, AudioHardwareCreateProcessTap); this Mac runs macOS \(v.majorVersion).\(v.minorVersion).\(v.patchVersion)")
    }
default:
    fail("usage: simaudio devices | simaudio tap --launchd <pid> [--out file.wav | --stream] [--mute]")
}
