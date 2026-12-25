// Tests of policy.swift without an audio device: made-up clients, buffers and times. tests/policy.rs
// compiles it after policy.swift and runs one case by name.

let ms: UInt64 = 1_000_000
var failed = false
func check<T: Equatable>(_ got: T, _ want: T, _ what: String, line: Int = #line) {
    if got != want {
        print("line \(line): \(what): got \(got), want \(want)")
        failed = true
    }
}

/// The helper's loop over `seconds`, a look every 0.5 s: when each tap start was tried.
func follow(_ f: inout Follower<Int>, _ clients: (UInt64) -> Set<Int>, from: UInt64 = 0, seconds: UInt64,
            starts: (UInt64) -> Bool) -> (tries: [UInt64], outcomes: [Follower<Int>.Outcome]) {
    var tries: [UInt64] = [], outcomes: [Follower<Int>.Outcome] = []
    for i in 1 ... seconds * 2 {
        let now = from + i * 500 * ms
        guard case .rebuild = f.step(clients(now), at: now) else { continue }
        tries.append(now / ms)
        outcomes.append(f.finished(started: starts(now), at: now))
    }
    return (tries, outcomes)
}

let cases: [String: () -> Void] = [
    // An hour of a tap that never starts: six tries, further and further apart, then one report.
    "backoff_is_bounded_and_reported": {
        var f = Follower(covered: [1])
        let (tries, outcomes) = follow(&f, { _ in [1, 2] }, seconds: 3600) { _ in false }
        check(tries, [500, 1000, 2000, 4000, 8000, 16000], "the tries")
        check(outcomes.last, .gaveUp(since: 500 * ms, failures: 6), "the report has the gap's start")
        check(outcomes.dropLast().allSatisfy { $0 == .retrying }, true, "one report")
        check(f.degraded, true, "degraded")
        check(f.covered, [1], "the old tap still counts")
    },
    "a_failed_rebuild_recovers": {
        var f = Follower(covered: [1])
        let (tries, outcomes) = follow(&f, { _ in [2] }, seconds: 10) { $0 >= 2000 * ms }
        check(tries, [500, 1000, 2000], "tried until it started")
        check(outcomes.last, .running(since: 500 * ms, failures: 2), "from the first try")
        check(f.behindSince, nil, "covered again")
        // The next change starts from the beginning.
        let again = follow(&f, { _ in [3] }, from: 10_000 * ms, seconds: 2) { _ in true }
        check(again.outcomes, [.running(since: 10_500 * ms, failures: 0)], "a new episode")
    },
    "other_clients_are_a_reason_to_try_again": {
        var f = Follower(covered: [1])
        _ = follow(&f, { _ in [2] }, seconds: 60) { _ in false }
        let (tries, outcomes) = follow(&f, { _ in [3] }, from: 60_000 * ms, seconds: 60) { _ in false }
        check(tries.count, 6, "six more tries, not one per look")
        check(outcomes.contains { if case .gaveUp = $0 { true } else { false } }, false, "already reported")
        check(f.behindSince, 500 * ms, "behind since the first change")
        // An app that quits: the clients are the running tap's again.
        check(f.step([1], at: 200_000 * ms), .caughtUp(since: 500 * ms), "nothing to rebuild")
        check(f.degraded, false, "no longer degraded")
        check(f.step([], at: 201_000 * ms), .wait, "no clients, nothing to tap")
    },
    // The old tap is stopped only when it hears nothing either; a new one that stays silent fails.
    "a_silent_new_tap_does_not_replace_one_that_hears": {
        check(Handover.after(looks: 1, oldHears: false), .takeOver, "a quiet device")
        check((1 ... 6).map { Handover.after(looks: $0, oldHears: true) }, [.wait, .wait, .wait, .wait, .wait, .giveUp], "the old tap hears")
        check(Handover.after(looks: 6, oldHears: false), .takeOver, "the old tap went quiet")
    },
    // 1 s of audio, a 700 ms gap, 1 s of audio, 300 ms with nothing at the end.
    "a_gap_is_filled_with_silence": {
        let start = 5000 * ms
        var t = Timeline(rate: 48000, start: start)
        for i in 0 ..< 100 { check(t.place(at: start + UInt64(i) * 10 * ms, frames: 480, rate: 48000), .init(silence: 0, skip: 0, frames: 480), "buffer \(i)") }
        check(t.place(at: start + 1700 * ms, frames: 480, rate: 48000), .init(silence: 33600, skip: 0, frames: 480), "after the gap")
        for i in 1 ..< 100 { _ = t.place(at: start + (1700 + UInt64(i) * 10) * ms, frames: 480, rate: 48000) }
        check(t.finish(at: start + 3000 * ms), 14400, "to the stop")
        check(t.frames, 3 * 48000, "3 s long")
        check(t.silence, 48000, "1 s of it silence")
    },
    "a_buffer_at_another_rate_keeps_its_length": {
        var t = Timeline(rate: 48000, start: 0)
        for i in 0 ..< 1000 { _ = t.place(at: nsOf(frames: i * 441, rate: 44100), frames: 441, rate: 44100) }
        check(abs(t.frames - 480_000) <= 1, true, "10 s at 44.1 kHz are 10 s: \(t.frames)")
        var odd = Timeline(rate: 48000, start: 0)
        for i in 0 ..< 1000 { _ = odd.place(at: nsOf(frames: i * 512, rate: 44100), frames: 512, rate: 44100) }
        check(abs(odd.frames - 557_278) <= 1, true, "parts of a frame add up: \(odd.frames)")
        check(t.silence + odd.silence, 0, "no silence")
    },
    "overlapping_taps_and_jitter": {
        var t = Timeline(rate: 48000, start: 0)
        _ = t.place(at: 0, frames: 4800, rate: 48000)
        check(t.place(at: 85 * ms, frames: 960, rate: 48000), .init(silence: 0, skip: 720, frames: 240), "what the old tap heard")
        check(t.place(at: 50 * ms, frames: 480, rate: 48000), .init(silence: 0, skip: 480, frames: 0), "all of it")
        check(t.place(at: 107 * ms, frames: 480, rate: 48000), .init(silence: 0, skip: 0, frames: 480), "2 ms late")
        check(t.silence, 0, "no silence")
    },
    "gaps_say_what_was_not_heard": {
        var g = Gaps()
        g.covered(since: 1000 * ms, to: 1200 * ms, failures: 0, heard: 1190 * ms)
        check(g.count, 0, "the old tap heard it all")
        g.covered(since: 2000 * ms, to: 2200 * ms, failures: 0, heard: 1500 * ms)
        g.covered(since: 3000 * ms, to: 9000 * ms, failures: 3, heard: 8990 * ms)
        check(g.list.map { [$0.from / ms, $0.to / ms] }, [[2000, 2200], [3000, 9000]], "gaps")
        var missed = Gaps()
        missed.covered(since: 2000 * ms, to: 2200 * ms, failures: 0, heard: 2190 * ms, missed: true)
        check(missed.list.map { [$0.from / ms, $0.to / ms] }, [[2000, 2200]], "a new app played while the old tap heard another")
        for i in 0 ..< 1000 { g.covered(since: UInt64(i) * 1000 * ms, to: UInt64(i) * 1000 * ms + 500 * ms, failures: 1, heard: 0) }
        check([g.count, g.list.count], [1002, Gaps.listed], "the list is bounded, the count isn't")
    },
    // A reader stalled for 100 buffers of a queue that holds 10.
    "a_stalled_reader_drops_and_counts": {
        var q = RecordQueue(limit: 10 * 100)
        for i in 0 ..< 100 where q.admit(size: 100, ticks: UInt64(i), frames: 20) { q.append(Data(count: 100)) }
        check(q.bytes.count, 1000, "bounded")
        check(q.dropped, 90 * 20, "every dropped frame is counted")
        check(q.drain().count, 1000, "the reader is back")
        check(q.admit(size: 100, ticks: 100, frames: 20), true, "room again")
        let drop = q.resumed()
        check([drop?.ticks, drop.map { UInt64($0.frames) }], [10, 1800], "from the first one dropped")
        check(q.resumed() == nil, true, "said once")
        check(RecordQueue.limit, 4 << 20, "the helper's limit")
    },
    "silence_is_suspect_only_while_playing": {
        var w = SilenceWatch()
        for i in 0 ..< 100 { w.look(playing: false, at: UInt64(i) * 500 * ms) }
        check(w.suspected, false, "a quiet device proves nothing")
        for i in 0 ..< 3 { w.look(playing: true, at: 60_000 * ms + UInt64(i) * 500 * ms) }
        check(w.suspected, true, "1 s of playing, all zeros")
        w.heardSound()
        check(w.suspected, false, "one sound proves the permission")
    },
]

let name = CommandLine.arguments.dropFirst().first ?? ""
if name == "list" {
    print(cases.keys.sorted().joined(separator: "\n"))
} else if let run = cases[name] {
    run()
    exit(failed ? 1 : 0)
} else {
    print("no case `\(name)`")
    exit(2)
}
