// simee host audio helper (built on demand by sim-audio; public Core Audio only). `devices` runs on
// any macOS; `tap` needs 14.2 and answers an error naming it before then. `policy.swift`, compiled
// ahead of this file, holds its decisions: when to rebuild, what silence to fill, what to drop.
//
//   simaudio devices
//       JSON: every host audio device (id, uid, name, input/output channels).
//   simaudio tap --launchd <pid> [--out file.wav] [--mute]
//       Taps the audio output of every process descending from the given launchd_sim (one simulated
//       device), following clients as they start and stop. --mute keeps the device silent on the
//       host while capturing (a per-device null sink). Runs until stdin closes or SIGTERM, then
//       writes a 16-bit stereo WAV (when --out is given) and prints JSON stats. The file runs from
//       the tap's start to the stop: time without a buffer is silence in it (#4103). The started line
//       comes up to about 1 s after the file's start when a playing device sounds silent.
//   simaudio tap --launchd <pid> --stream [--mute]
//       The same tap for a recording (#1057): waits for the device's first audio client for as long
//       as it runs, prints the started line (with the host timebase), then streams every buffer as
//       a binary record on stdout: host ticks of its first sample (u64 LE, the IO proc's input
//       AudioTimeStamp.mHostTime), frames (u32 LE), flags (u32 LE: 1 = a tap was rebuilt or buffers
//       were dropped before it, 2 = the end, 4 = the audio is unknown from here, 8 = a status), the
//       sample rate of its tap (u32 LE: a rebuilt tap may run at another), then frames x 2 s16le
//       samples. The records flagged 4 and 8 have no samples. 4 (#3144) carries the host time a
//       rebuild began, or the reader fell behind: until the next buffer flagged 1 the device's
//       audio is unknown or partial. 8 (#4103) says what went wrong since its host time: the rate
//       field is the kind (1 = dropped, 2 = degraded, 3 = silent while playing) and the frames
//       field its number (frames dropped; failed rebuilds; ms). Ends with an end record and the
//       stats line.
import CoreAudio
import CoreGraphics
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

let flagRebuilt: UInt32 = 1, flagEnd: UInt32 = 2, flagRebuilding: UInt32 = 4, flagStatus: UInt32 = 8
let statusDropped = 1, statusDegraded = 2, statusSilent = 3

let timebase: mach_timebase_info_data_t = {
    var tb = mach_timebase_info_data_t()
    mach_timebase_info(&tb)
    return tb
}()
func ns(_ ticks: UInt64) -> UInt64 { UInt64(Double(ticks) * Double(timebase.numer) / Double(timebase.denom)) }
func uptime() -> UInt64 { ns(mach_absolute_time()) }
func ticks(_ ns: UInt64) -> UInt64 { UInt64(Double(ns) * Double(timebase.denom) / Double(timebase.numer)) }

final class Capture: @unchecked Sendable {
    let lock = NSLock()
    /// The file's audio: silence (frames), then samples. Silence is kept as a count, so an idle hour
    /// costs no memory.
    var chunks: [(silence: Int, pcm: Data)] = []
    var frames = 0, sumSq = 0.0, peak: Float = 0
    let keep: Bool
    /// Stream mode: records waiting for the writer thread (the IO proc never writes to the pipe).
    let stream: Bool
    var queue = RecordQueue()
    var rebuilt = false
    var stopWriting = false
    /// The tap whose buffers count, and the one that replaces it at its first buffer.
    var current = 0, next: Int?
    let switched = DispatchSemaphore(value: 0)
    /// At the last takeover: when the old tap's audio ended, and the new one's first buffer.
    var takeover: (heard: UInt64, first: UInt64) = (0, .max)
    /// File mode's place for each buffer; made when the first tap starts.
    var timeline: Timeline?
    /// When the audio so far ends.
    var end: UInt64 = 0
    /// When the last buffer with a sample other than zero ends: the tap of an app that quit goes on
    /// delivering zeros.
    var soundEnd: UInt64 = 0
    var watch = SilenceWatch()
    init(keep: Bool, stream: Bool) { self.keep = keep; self.stream = stream }
    func locked<T>(_ f: () -> T) -> T {
        lock.lock(); defer { lock.unlock() }
        return f()
    }
    func add(_ list: UnsafeMutableAudioBufferListPointer, from session: Int, hostTime: UInt64, rate: Int) {
        lock.lock(); defer { lock.unlock() }
        if session == next { promote(first: ns(hostTime)) }
        guard session == current else { return }
        // The tap aggregate delivers interleaved stereo float32 in one buffer.
        for b in list {
            guard let d = b.mData else { continue }
            let f = d.assumingMemoryBound(to: Float.self)
            let channels = max(1, Int(b.mNumberChannels))
            let n = Int(b.mDataByteSize) / 4 / channels
            let at = ns(hostTime)
            // The tap this one replaced may have heard its first frames already.
            let skip = overlap(at: at, frames: n, rate: rate, end: end)
            var sound = false
            for i in skip * channels ..< n * channels {
                let v = max(-1, min(1, f[i]))
                if v != 0 { sound = true }
                sumSq += Double(v * v)
                peak = max(peak, abs(v))
            }
            if peak > 0 { watch.heardSound() }
            frames += n - skip
            if stream {
                record(f, channels: channels, from: skip, to: n, hostTime: hostTime + ticks(nsOf(frames: skip, rate: rate)), rate: rate)
            } else if let place = timeline?.place(at: at, frames: n, rate: rate), keep {
                append(f, channels: channels, from: skip, to: n, place: place)
            }
            end = max(end, at + nsOf(frames: n, rate: rate))
            if sound { soundEnd = end }
        }
    }
    /// The new tap's buffers count from here, and the old one's no longer (lock held).
    func promote(first: UInt64) {
        guard let id = next else { return }
        takeover = (end, first)
        current = id
        next = nil
        rebuilt = true
        switched.signal()
    }
    /// A frame's stereo samples: mono doubles, channels past two are left out.
    func sample(_ f: UnsafeMutablePointer<Float>, _ channels: Int, _ frame: Int, _ side: Int) -> Int16 {
        Int16(max(-1, min(1, f[frame * channels + (channels == 1 ? 0 : side)])) * 32767).littleEndian
    }
    func append(_ f: UnsafeMutablePointer<Float>, channels: Int, from: Int, to: Int, place: Timeline.Place) {
        if place.silence > 0 || chunks.isEmpty { chunks.append((place.silence, Data())) }
        let last = chunks.count - 1
        for k in 0 ..< place.frames {
            // At the file's rate a frame is a frame; a tap rebuilt at another is resampled (nearest).
            let i = place.frames == to - from ? from + k : from + k * (to - from) / place.frames
            for side in 0 ..< 2 {
                withUnsafeBytes(of: sample(f, channels, i, side)) { chunks[last].pcm.append(contentsOf: $0) }
            }
        }
    }
    func record(_ f: UnsafeMutablePointer<Float>, channels: Int, from: Int, to: Int, hostTime: UInt64, rate: Int) {
        guard to > from, queue.admit(size: 20 + (to - from) * 4, ticks: hostTime, frames: to - from) else { return }
        reportDrop()
        var r = head(hostTime: hostTime, frames: to - from, flags: rebuilt ? flagRebuilt : 0, rate: rate)
        rebuilt = false
        for i in from ..< to {
            for side in 0 ..< 2 { withUnsafeBytes(of: sample(f, channels, i, side)) { r.append(contentsOf: $0) } }
        }
        queue.append(r)
    }
    /// The reader caught up: the audio is unknown from the first buffer dropped to the next one kept
    /// (lock held).
    func reportDrop() {
        guard let drop = queue.resumed() else { return }
        queue.append(head(hostTime: drop.ticks, frames: 0, flags: flagRebuilding, rate: 0))
        queue.append(head(hostTime: drop.ticks, frames: drop.frames, flags: flagStatus, rate: statusDropped))
        rebuilt = true
    }
    /// A record without samples (stream mode only).
    func mark(at ns: UInt64, flags: UInt32, value: Int = 0, kind: Int = 0) {
        guard stream else { return }
        locked { queue.append(head(hostTime: ticks(ns), frames: value, flags: flags, rate: kind)) }
    }
    func head(hostTime: UInt64, frames: Int, flags: UInt32, rate: Int) -> Data {
        var d = Data(capacity: 20 + frames * 4)
        withUnsafeBytes(of: hostTime.littleEndian) { d.append(contentsOf: $0) }
        for v in [UInt32(clamping: frames), flags, UInt32(clamping: rate)] {
            withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) }
        }
        return d
    }
}

/// Writes a 16-bit stereo WAV; its silence is a hole in the file where the disk can keep one.
func writeWav(_ chunks: [(silence: Int, pcm: Data)], tail: Int, rate: Int, to path: String) throws {
    let bytes = chunks.reduce(tail * 4) { $0 + $1.silence * 4 + $1.pcm.count }
    var d = Data()
    func u32(_ v: Int) { withUnsafeBytes(of: UInt32(clamping: v).littleEndian) { d.append(contentsOf: $0) } }
    func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
    d.append(contentsOf: Array("RIFF".utf8)); u32(36 + bytes); d.append(contentsOf: Array("WAVE".utf8))
    d.append(contentsOf: Array("fmt ".utf8)); u32(16); u16(1); u16(2); u32(rate)
    u32(rate * 4); u16(4); u16(16)
    d.append(contentsOf: Array("data".utf8)); u32(bytes)
    try d.write(to: URL(fileURLWithPath: path))
    let file = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
    var at = UInt64(d.count)
    for c in chunks {
        at += UInt64(c.silence * 4)
        try file.seek(toOffset: at)
        try file.write(contentsOf: c.pcm)
        at += UInt64(c.pcm.count)
    }
    try file.truncate(atOffset: UInt64(d.count + bytes))
    try file.close()
}

/// Whether a process of the device is running its output now.
func playing(_ clients: some Sequence<AudioObjectID>) -> Bool {
    clients.contains { prop($0, kAudioProcessPropertyIsRunningOutput, UInt32(0)) != 0 }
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
    /// changed (kAudioDevicePermissionsError), so a change of clients makes all three anew.
    final class Session {
        let id: Int
        var tap = AudioObjectID(0), agg = AudioObjectID(0)
        var proc: AudioDeviceIOProcID?
        var rate = 48000
        init(id: Int) { self.id = id }
        func stop() {
            if agg != 0 { AudioDeviceStop(agg, proc) }
            if let proc, agg != 0 { AudioDeviceDestroyIOProcID(agg, proc) }
            if agg != 0 { AudioHardwareDestroyAggregateDevice(agg) }
            if tap != 0 { AudioHardwareDestroyProcessTap(tap) }
            tap = 0; agg = 0; proc = nil
        }
    }
    var sessions = 0
    func start(_ procs: [AudioObjectID]) -> Session? {
        let desc = CATapDescription(stereoMixdownOfProcesses: procs)
        desc.name = "simee device tap"
        desc.isPrivate = true
        desc.muteBehavior = mute ? .muted : .unmuted
        let s = Session(id: sessions)
        sessions += 1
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
        let rate = s.rate, id = s.id
        let made = AudioDeviceCreateIOProcIDWithBlock(&s.proc, s.agg, nil) { _, input, inputTime, _, _ in
            capture.add(UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input)), from: id,
                        hostTime: inputTime.pointee.mHostTime, rate: rate)
        }
        // The first tap's start is the file's; a rebuilt one's first buffer takes over from the old.
        capture.locked {
            if id == 0 {
                let now = uptime()
                if !stream { capture.timeline = Timeline(rate: rate, start: now); capture.end = now }
            } else {
                capture.next = id
            }
        }
        guard made == 0, AudioDeviceStart(s.agg, s.proc) == 0 else {
            capture.locked { if capture.next == id { capture.next = nil } }
            s.stop()
            return nil
        }
        return s
    }
    guard var session = start(clients) else {
        fail("could not create a process tap of the device's audio (is System Audio Recording allowed for the app that runs simee?)")
    }
    let rate = session.rate
    let screenAccess = CGPreflightScreenCaptureAccess()
    // What the caller's message about the permission is made from (`permission.rs`).
    func evidence() -> [String: Any] {
        capture.locked {
            ["screen_access": screenAccess, "heard": capture.watch.heard,
             "silent_while_playing_ms": Int(capture.watch.silentWhilePlaying / 1_000_000)]
        }
    }
    // Looks for the sign of a missing permission: a device that plays into a tap that hears nothing.
    func look(_ procs: some Sequence<AudioObjectID>) {
        guard !screenAccess, !capture.locked({ capture.watch.heard }) else { return }
        let on = playing(procs)
        capture.locked { capture.watch.look(playing: on, at: uptime()) }
    }
    if stream {
        json(["started": true, "sample_rate": rate, "clients": clients.count, "stream": true, "channels": 2,
              "timebase_numer": Int(timebase.numer), "timebase_denom": Int(timebase.denom)])
    } else {
        // A device that is playing now says so before the caller goes on: at most a little over 1 s,
        // and only until the first sound. A quiet one isn't waited for.
        while !screenAccess {
            look(clients)
            let done = capture.locked { capture.watch.heard || capture.watch.suspected }
            if done || !playing(clients) { break }
            if stop.wait(timeout: .now() + 0.05) == .success {
                stop.signal() // for the loop below
                break
            }
        }
        json(["started": true, "sample_rate": rate, "clients": clients.count, "evidence": evidence()])
    }
    fflush(stdout)
    // Stream mode: a writer thread empties the records every 20 ms, so the IO proc never blocks
    // on the pipe.
    let writerDone = DispatchSemaphore(value: 0)
    if stream {
        Thread.detachNewThread {
            while true {
                let (last, data) = capture.locked { (capture.stopWriting, capture.queue.drain()) }
                if !data.isEmpty { FileHandle.standardOutput.write(data) }
                if last { break }
                Thread.sleep(forTimeInterval: 0.02)
            }
            writerDone.signal()
        }
    }

    // Meanwhile follow the device's audio clients. The running tap stays until the rebuilt one hands
    // over its first buffer (two taps of one process run side by side), so a rebuild loses at most
    // a buffer of what the old tap could hear, and one that fails leaves the old tap running.
    var follower = Follower(covered: Set(clients))
    var gaps = Gaps()
    var saidSilent = false
    // Waits until the new tap's first buffer takes over, or lets it take over from a quiet old one.
    // False: the new one hears nothing while the old one does (`Handover`), or the capture stops.
    func handOver() -> Bool {
        var looks = 0
        while true {
            let before = capture.locked { capture.soundEnd }
            if capture.switched.wait(timeout: .now() + Handover.look) == .success { return true }
            looks += 1
            var next = Handover.after(looks: looks, oldHears: capture.locked { capture.soundEnd } > before)
            if next == .wait, stop.wait(timeout: .now()) == .success {
                stop.signal() // for the loop below
                next = .giveUp
            }
            if next == .wait { continue }
            // Its first buffer may have come just now: then it has taken over.
            let pending = capture.locked { () -> Bool in
                guard capture.next != nil else { return false }
                if next == .takeOver { capture.promote(first: .max) } else { capture.next = nil }
                return true
            }
            if pending && next == .giveUp { return false }
            capture.switched.wait()
            return true
        }
    }
    while stop.wait(timeout: .now() + 0.5) == .timedOut {
        let now = Set(deviceClients(root: root))
        // Only the clients the running tap covers: it can't hear the others, whatever is allowed.
        look(follower.covered)
        if !saidSilent, let ms = capture.locked({ capture.watch.suspected ? Int(capture.watch.silentWhilePlaying / 1_000_000) : nil }) {
            saidSilent = true
            capture.mark(at: uptime(), flags: flagStatus, value: ms, kind: statusSilent)
        }
        let noticed = uptime()
        switch follower.step(now, at: noticed) {
        case .wait: continue
        case let .caughtUp(since):
            capture.locked { capture.rebuilt = true }
            gaps.covered(since: since, to: noticed, failures: 1, heard: noticed)
            continue
        case let .rebuild(first):
            // Marked once, before the new tap starts: the audio is unknown, not quiet, until its
            // first buffer.
            if first { capture.mark(at: noticed, flags: flagRebuilding) }
        }
        // Whether an app the old tap can't hear plays: looked at before and after the rebuild.
        let unheard = now.subtracting(follower.covered)
        var missed = playing(unheard)
        var fresh = start(Array(now))
        let at = uptime()
        if let made = fresh {
            if handOver() {
                session.stop()
                session = made
            } else {
                made.stop()
                fresh = nil
            }
        }
        missed = missed || playing(unheard)
        switch follower.finished(started: fresh != nil, at: uptime()) {
        case let .running(since, failures):
            let (heard, begins) = capture.locked { capture.takeover }
            // An app only the new tap can hear was lost until its first buffer, however late that came
            // (.max: none did, the device was quiet).
            let to = missed && begins != .max ? max(at, begins) : min(at, begins)
            gaps.covered(since: since, to: to, failures: failures, heard: heard, missed: missed)
        case .retrying: break
        case let .gaveUp(since, failures): capture.mark(at: since, flags: flagStatus, value: failures, kind: statusDegraded)
        }
        // Stdout is the binary stream in stream mode: the debug line goes to stderr there.
        if ProcessInfo.processInfo.environment["SIMAUDIO_DEBUG"] != nil {
            let line = "{\"retap\":\(now.count),\"started\":\(fresh != nil)}\n"
            (stream ? FileHandle.standardError : FileHandle.standardOutput).write(Data(line.utf8))
        }
    }
    session.stop()
    let stopped = uptime()
    if let since = follower.behindSince, follower.failures > 0 {
        gaps.covered(since: since, to: stopped, failures: follower.failures, heard: stopped)
    }
    if stream {
        capture.locked { capture.stopWriting = true }
        writerDone.wait()
        capture.locked {
            capture.reportDrop()
            capture.queue.append(capture.head(hostTime: 0, frames: 0, flags: flagEnd, rate: 0))
        }
        FileHandle.standardOutput.write(capture.locked { capture.queue.drain() })
    }
    let proof = evidence()
    capture.lock.lock()
    let tail = capture.timeline?.finish(at: stopped) ?? 0
    let begun = capture.timeline?.start ?? 0
    let frames = capture.timeline?.frames ?? capture.frames
    // The level is the audio's own: silence put in for time without a buffer isn't in it.
    let samples = capture.frames * 2
    let rms = samples > 0 ? sqrt(capture.sumSq / Double(samples)) : 0
    var result: [String: Any] = ["frames": frames, "sample_rate": rate, "duration_ms": frames * 1000 / max(1, rate),
                                 "rms": rms, "peak": Double(capture.peak), "dbfs": rms > 0 ? 20 * log10(rms) : -160,
                                 "evidence": proof]
    if stream {
        result["dropped_frames"] = capture.queue.dropped
    } else {
        // Times are the file's: ms from its start.
        func ms(_ t: UInt64) -> Int { Int((max(t, begun) - begun) / 1_000_000) }
        result["silence_ms"] = (capture.timeline?.silence ?? 0) * 1000 / max(1, rate)
        result["gap_count"] = gaps.count
        result["gaps"] = gaps.list.map { ["start_ms": ms($0.from), "duration_ms": Int(($0.to - $0.from) / 1_000_000)] }
        if follower.degraded, let since = follower.behindSince {
            result["degraded"] = ["since_ms": ms(since), "failures": follower.failures]
        }
    }
    if let out {
        do {
            try writeWav(capture.chunks, tail: tail, rate: rate, to: out)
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
