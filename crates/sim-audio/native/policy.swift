// The tap helper's decisions, with no Core Audio in them (#4103): when to rebuild a tap and when to
// stop trying, where a buffer goes in a file, what a full queue drops, and when silence looks like a
// missing permission. `policy_test.swift` drives them with made-up times (tests/policy.rs builds and
// runs it); `simaudio.swift` follows this file in the helper's one source (`HELPER_SOURCE`). Times
// are nanoseconds of the host's uptime clock.
import Foundation

let nsPerSec = 1_000_000_000.0

func nsOf(frames: Int, rate: Int) -> UInt64 { UInt64(Double(max(0, frames)) * nsPerSec / Double(max(1, rate))) }
func framesIn(ns: UInt64, rate: Int) -> Int { Int((Double(ns) * Double(rate) / nsPerSec).rounded()) }

/// When a failed rebuild may be tried again: 0.5 s after the first failure, then twice as long each
/// time. After `limit` failures in a row (15.5 s) it is not tried again.
struct Backoff {
    static let limit = 6
    static let first: UInt64 = 500_000_000
    private(set) var failures = 0
    private var next: UInt64 = 0
    var gaveUp: Bool { failures >= Backoff.limit }
    func due(at now: UInt64) -> Bool { !gaveUp && now >= next }
    mutating func failed(at now: UInt64) {
        next = now + Backoff.first << UInt64(min(failures, 16))
        failures += 1
    }
}

/// Follows a device's audio clients. A running tap's list of processes can't change, so a change
/// needs a rebuilt tap; the running one stays until the rebuilt one starts.
struct Follower<Client: Hashable> {
    enum Step: Equatable {
        /// Nothing to do now.
        case wait
        /// Start a tap over the clients, then say how it went with `finished`. `first`: the device
        /// was covered until now.
        case rebuild(first: Bool)
        /// The clients went back to those the running tap covers, so a pending rebuild isn't needed.
        /// The device wasn't covered from `since` until now.
        case caughtUp(since: UInt64)
    }
    enum Outcome: Equatable {
        /// The new tap covers the device; `failures` attempts failed before it.
        case running(since: UInt64, failures: Int)
        case retrying
        /// The last attempt failed too: the device isn't covered from `since`. Said once.
        case gaveUp(since: UInt64, failures: Int)
    }
    private(set) var covered: Set<Client>
    /// When the running tap stopped covering every client.
    private(set) var behindSince: UInt64?
    private(set) var failures = 0
    private(set) var degraded = false
    private var backoff = Backoff()
    private var tried: Set<Client> = []

    init(covered: Set<Client>) { self.covered = covered }

    mutating func step(_ clients: Set<Client>, at now: UInt64) -> Step {
        // A device with no client has nothing to tap.
        guard !clients.isEmpty else { return .wait }
        if clients == covered {
            guard let since = behindSince else { return .wait }
            reset()
            return .caughtUp(since: since)
        }
        // Other clients are a reason to try again after giving up; the same ones aren't.
        if backoff.gaveUp && clients != tried { backoff = Backoff() }
        guard backoff.due(at: now) else { return .wait }
        tried = clients
        let first = behindSince == nil
        if first { behindSince = now }
        return .rebuild(first: first)
    }
    mutating func finished(started: Bool, at now: UInt64) -> Outcome {
        let since = behindSince ?? now
        if started {
            let before = failures
            covered = tried
            reset()
            return .running(since: since, failures: before)
        }
        backoff.failed(at: now)
        failures += 1
        if backoff.gaveUp && !degraded {
            degraded = true
            return .gaveUp(since: since, failures: failures)
        }
        return .retrying
    }
    private mutating func reset() {
        behindSince = nil
        failures = 0
        degraded = false
        backoff = Backoff()
    }
}

/// The rebuilt tap started, and the old one runs until its first buffer. What to do when that takes
/// long: a device with nothing playing sends no buffer, or only zeros, but while the old tap still
/// hears sound a new one that gets no buffer is slow, or dead.
enum Handover: Equatable {
    /// How long one look lasts.
    static let look = 0.5
    /// Looks before a tap that hears nothing, while the old one does, counts as failed.
    static let looks = 6
    case wait, takeOver, giveUp

    /// After look number `looks`; `oldHears`: the old tap heard sound during it.
    static func after(looks: Int, oldHears: Bool) -> Handover {
        if !oldHears { return .takeOver }
        return looks >= Handover.looks ? .giveUp : .wait
    }
}

/// Frames at the start of a buffer that the audio before it (which ended at `end`) already covers:
/// two taps overlap while one replaces the other. Less than half a buffer is jitter, not overlap.
func overlap(at ns: UInt64, frames: Int, rate: Int, end: UInt64) -> Int {
    guard ns + nsOf(frames: frames, rate: rate) / 2 < end else { return 0 }
    return min(frames, framesIn(ns: end - ns, rate: rate))
}

/// Where a file's samples go: each buffer at its own time from the file's start, with silence where
/// no buffer came, so a time in the file is a time of the capture.
struct Timeline {
    struct Place: Equatable {
        /// Frames of silence before the buffer.
        var silence: Int
        /// The buffer's own first frames to leave out: the file has that time already.
        var skip: Int
        /// Frames the rest of the buffer makes at the file's rate.
        var frames: Int
    }
    let rate: Int
    let start: UInt64
    /// The time the audio so far ends.
    private(set) var end: UInt64
    /// Frames in the file, silence included.
    private(set) var frames = 0
    private(set) var silence = 0
    /// The part of a frame a buffer at another rate left over.
    private var carry = 0.0

    init(rate: Int, start: UInt64) { self.rate = max(1, rate); self.start = start; end = start }

    mutating func place(at ns: UInt64, frames n: Int, rate from: Int) -> Place {
        let length = nsOf(frames: n, rate: from)
        let skip = overlap(at: ns, frames: n, rate: from, end: end)
        var place = Place(silence: 0, skip: skip, frames: n - skip)
        if ns > end + length / 2 { place.silence = fill(to: ns) }
        if from != rate {
            let exact = Double(n - skip) * Double(rate) / Double(max(1, from)) + carry
            place.frames = Int(exact)
            carry = exact - Double(place.frames)
        }
        frames += place.frames
        end = max(end, ns + length)
        return place
    }
    /// The silence at the file's end, when the capture stopped at `ns` with no buffer up to there.
    mutating func finish(at ns: UInt64) -> Int {
        guard ns > end else { return 0 }
        let n = fill(to: ns)
        end = ns
        return n
    }
    private mutating func fill(to ns: UInt64) -> Int {
        let n = max(0, framesIn(ns: ns - start, rate: rate) - frames)
        frames += n
        silence += n
        return n
    }
}

/// The times a tap didn't cover the device, as a capture reports them.
struct Gaps {
    /// Less than this is a buffer's jitter.
    static let least: UInt64 = 20_000_000
    /// The list stops here; `count` goes on.
    static let listed = 64
    private(set) var list: [(from: UInt64, to: UInt64)] = []
    private(set) var count = 0
    /// The tap covers the device again at `to`. All the time since `since` is a gap when an app the
    /// old tap didn't cover was playing (`missed`) or rebuilds failed; otherwise only what the old
    /// tap didn't hear is (its audio ended at `heard`).
    mutating func covered(since: UInt64, to: UInt64, failures: Int, heard: UInt64, missed: Bool = false) {
        let from = missed || failures > 0 ? since : max(since, heard)
        guard to > from + Gaps.least else { return }
        count += 1
        if list.count < Gaps.listed { list.append((from, to)) }
    }
}

/// Records waiting for the writer thread, at most `limit` bytes of them: past that a buffer is
/// dropped and counted, so a reader that stalls costs audio, not memory.
struct RecordQueue {
    /// About 20 s of 48 kHz stereo.
    static let limit = 4 << 20
    let limit: Int
    private(set) var bytes = Data()
    /// Every frame dropped so far.
    private(set) var dropped = 0
    /// The drop under way: the time (host ticks) of its first frame, and its frames.
    private(set) var dropping: (ticks: UInt64, frames: Int)?

    init(limit: Int = RecordQueue.limit) { self.limit = limit }

    /// Whether `size` more bytes fit; if not, the buffer they were is counted as dropped.
    mutating func admit(size: Int, ticks: UInt64, frames: Int) -> Bool {
        if bytes.count + size <= limit { return true }
        dropped += frames
        dropping = (dropping?.ticks ?? ticks, (dropping?.frames ?? 0) + frames)
        return false
    }
    /// The drop that just ended, once.
    mutating func resumed() -> (ticks: UInt64, frames: Int)? {
        defer { dropping = nil }
        return dropping
    }
    mutating func append(_ data: Data) { bytes.append(data) }
    /// Takes what is waiting to be written.
    mutating func drain() -> Data {
        defer { bytes = Data() }
        return bytes
    }
}

/// Whether a tap's silence looks like a missing System Audio Recording permission. macOS has no
/// public way to read that permission, and a tap without it starts and hands over zeros. So this
/// infers it: the device plays, and not one sample was other than zero.
struct SilenceWatch {
    /// Playing this long with only zeros is suspect.
    static let suspect: UInt64 = 1_000_000_000
    /// A sample other than zero came: the permission is there.
    private(set) var heard = false
    /// How long the device played before that.
    private(set) var silentWhilePlaying: UInt64 = 0
    private var last: UInt64?
    var suspected: Bool { !heard && silentWhilePlaying >= SilenceWatch.suspect }

    mutating func heardSound() { heard = true }
    /// `playing`: a client of the device is running its output at `now`.
    mutating func look(playing: Bool, at now: UInt64) {
        if let last, playing, !heard { silentWhilePlaying += now - last }
        last = playing ? now : nil
    }
}
