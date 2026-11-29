# The performance store's format (#664)

simee keeps performance data twice: a time series per device (always-on metrics, queryable by
device, metric and time range) and in-depth records (capture artifacts and detailed events, each
a directory with a `manifest.json`). This page records which format the series use and what it
costs. The code is `crates/sim-core/src/perf/`, and the API is `perf_*` (docs/api.md,
"Performance store").

## Decision

The series use **simee's own segment files**: Gorilla-style blocks (delta-of-delta timestamps,
XOR'd floats, at most 120 samples a block), framed with a length and a CRC-32, in one file per
device, tier and segment span. Record manifests are **JSON**, and an append-only `index.jsonl`
lists them.

- It needs no new dependency. The codec, rollups, tier choice, retention and recovery are pure
  Rust in `sim-core`, with unit tests that need no device. `lz4_flex` turned out not to be
  needed: the XOR coding already brings a sample to about 3.4 bytes.
- It is the cheapest to write: about 0.5 µs a sample, rollups included (below).
- Recovery is simple. A file is frames back to back, so a torn write fails a frame's length or
  CRC check. Readers stop before that frame. A writer cuts the file back to the last whole frame
  before it appends.

| Option | Measured here | Not chosen because |
| --- | --- | --- |
| Own segments | 3.1 MB per device-day raw (1.45 MB with 120-sample blocks), 1.6 µs a sample, 2.6 ms for 24 h at 10 s | — |
| SQLite (`rusqlite` bundled) | 8.6 MB per device-day raw (the same samples, Python's `sqlite3` 3.45.1, a `WITHOUT ROWID` table keyed by metric and time) | 5.9x the bytes, a C dependency and its build time. Its insert cost wasn't measured from Rust: the Python driver's 4.8 µs a sample includes the interpreter |
| `redb` | not measured | A new dependency, and a key-value shape for range scans. The segment files already meet the budget |

Rollups, retention and crash safety, which SQLite would have provided, are small here and tested:

- Rollups are computed from raw samples as each hour closes, so min, max, mean, p95 and count are
  exact. A query the 10 s or 1 min tier answers rolls the hour still open up on the fly.
- Retention deletes whole closed segments, and it is enforced (see "Retention").
- A crash between a rollup and the rename that closes its hour rolls that hour up twice. Reads
  drop the duplicate points by time.

## Layout

```text
~/.simee/perf/                       ($SIMEE_PERF_DIR overrides)
  series/<device>/raw/<start>.open    the hour being written (1 h segments)
  series/<device>/raw/<start>.seg     a closed hour: never changes again
  series/<device>/10s/<start>.seg     10 s rollups (1-day segments)
  series/<device>/1m/<start>.seg      1 min rollups (7-day segments)
  series/<device>/writer.lock         held by the one writer (an OS file lock)
  records/<device>/<id>/manifest.json a record, beside its artifact
  records/index.jsonl                 every manifest, a line each; deletions as {"deleted": id}
  retention.json                      raw_h, mid_d, long_d, records_gb
```

A segment's name is its start time in Unix ms, a multiple of its span. A rollup bucket therefore
never crosses two segments, and pruning by age deletes whole files. Directories are created 0700
and files 0600 (a record's artifact can be a heap dump), and a root that exists with looser
bits is repaired to 0700.

## Live reads

A writer keeps each metric's last 15 minutes in memory. Samples reach the disk in blocks of 120
or every 10 s of sample time (`FLUSH_MS`), whichever comes first.

- In the process that owns the device's writer, a query reads the disk and the writer's memory
  (`Store::query`), so `perf_series` has the newest sample, at every step.
- The 10 s and 1 min tiers have a point for an hour only once it closes. A query they answer rolls
  the open hour's raw samples up on the fly, so a 24 h chart at 144 s or `last_s: 3600` at 10 s
  reaches now instead of ending at the last hour boundary. A bucket the disk also has keeps the
  disk's point.
- Another process reads the disk only (`Store::query_disk`). It is **at most 10 s plus the
  sampling interval behind** the writer while the writer samples (each `push` flushes what is
  due), and further only while the writer is idle: an owner that can go quiet calls
  `Writer::tick` from a timer. Asking the owner over the API for its memory is not built; one
  process per host should own the writers (the `simee serve` that runs the samplers).
- A time-based flush writes short blocks, so the raw tier costs about 7.2 bytes a sample, up
  from 3.4 (the frame header is paid per 10 samples a metric, not 120). Raw samples live 24 h,
  so the cost is bounded: 3.1 MB a device-day.

## Retention

Retention is enforced by the writer, holding its device's `writer.lock`: when it opens, whenever
an hour closes (the moment the oldest raw hour ages out), and every 10 minutes of sample time on
`push` and `Writer::tick`. A pass deletes closed segments older than each tier keeps (raw 24 h,
10 s 7 days, 1 min 90 days by default), then the records that ended before the 1 min tier's age,
then the oldest records until the rest fit in `records_gb` (5 GB by default, all devices
together). `Store::prune` (what `perf_retention` runs after a change) prunes every device whose
lock it can take, so a device with a live writer is left to that writer: a changed retention
applies there within 10 minutes of sample time. A prune that fails is retried at the next
interval.

## Crashes and power loss

What can be lost:

- A process crash (SIGKILL) loses the samples the writer still held: at most 10 s of each metric
  (the blocks already written are in the OS's cache and survive the process).
- A power loss or kernel crash can also lose what the OS had not yet written back of the open
  hour's raw file. The raw file is flushed to disk when its hour closes, and each rollup as it is
  written, so a closed hour is whole.
- `retention.json`, the record index's rewrite and each closed segment's rename are written to a
  temporary file, flushed, renamed over, and the directory flushed, so a power loss leaves the
  old file or the new one, never an empty `index.jsonl` with the record directories still there.
- An index line is appended without a flush: a power loss can drop the newest record's line
  (its directory stays, and a prune does not see it).
- A crash between a rollup and the rename rolls the hour up twice, which a read drops. The
  `to` of `perf_metrics` for such a segment can be early by up to an hour.

## Measurements

The benchmark is one device recording five metrics at 1 Hz for a simulated day (432,005 samples).
The metrics are `frames.fps` (60 with dips), `frames.long`, `cpu.pct` to 0.1 %, `mem.footprint`
drifting in 16 KiB pages, and `energy.w` to 0.01 W. Each round writes the day, queries it, then
opens a writer on a full hour's segment with half a frame on its end.

```bash
cargo run --release -p simee-core --example perf_bench 5
(cd "$(mktemp -d)" && python3 -I "$OLDPWD/docs/research/perf-store-sqlite.py" 3)   # the SQLite comparison
```

The first run (2026-11-29, a Linux cloud VM, 4 vCPU Intel Xeon @ 2.10 GHz) measured 120-sample
blocks only. The numbers below are from the second, after the 10 s flush, the pruning and the
live rollup were added, run on the macOS development host. Each number is the
median of 5 rounds. The run skipped the quiet-host gate (docs/research/bench-protocol.md), so
these numbers guide the design and are not table rows for docs/benchmarks.md.

| Measure | Result |
| --- | --- |
| Write cost | 1,571 ns a sample, including block encoding, the file writes, the 10 s flushes, the hourly rollups and the pruning (522 ns with 120-sample blocks only) |
| Raw tier, one device-day | 3,118,435 bytes (7.2 bytes a sample; 1,453,622 with 120-sample blocks) |
| 10 s tier, one device-day | 591,491 bytes |
| 1 min tier, one device-day | 94,507 bytes |
| Kept at the default retention (raw 24 h, 10 s 7 days, 1 min 90 days) | 15.03 MiB a device in steady state, under the 50 MB (47.7 MiB) per device-month budget |
| On disk after 30 days, with the pruning running | 9.63 MiB a device (1 day raw, 7 days of 10 s, 30 days of 1 min) |
| Written in 30 days, never pruned | 108.85 MiB a device: why retention is enforced, not left to a caller |
| Query: 24 h of one metric at 10 s (8,641 points, the open hour included) | 2.56 ms |
| Query: 24 h of all five metrics at 10 s | 10.62 ms |
| Open a writer on a torn full-hour segment (scan, cut, reopen, prune) | 0.50 ms |

Reading a metric checks each block's name before decoding it. Before that check, a 24 h query
for one metric took 9.4 ms, because it decoded the other four metrics' blocks too.

## Not yet

- No sampler writes the series yet. The always-on monitors are #665 (iOS) and #666 (Android),
  and the captures that add records are #668 and #669.
- The desktop's Performance pane needs the tabbed sidebar (#662).
- Another process can't ask the writer for its in-memory head over the API: it reads the disk, up
  to 10 s behind (see "Live reads").
