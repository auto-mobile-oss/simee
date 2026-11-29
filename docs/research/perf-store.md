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
| Own segments | 1.45 MB per device-day raw, 0.5 µs a sample, 3.6 ms for 24 h at 10 s | — |
| SQLite (`rusqlite` bundled) | 8.6 MB per device-day raw (the same samples, Python's `sqlite3` 3.45.1, a `WITHOUT ROWID` table keyed by metric and time) | 5.9x the bytes, a C dependency and its build time. Its insert cost wasn't measured from Rust: the Python driver's 4.8 µs a sample includes the interpreter |
| `redb` | not measured | A new dependency, and a key-value shape for range scans. The segment files already meet the budget |

Rollups, retention and crash safety, which SQLite would have provided, are small here and tested:

- Rollups are computed from raw samples as each hour closes, so min, max, mean, p95 and count are
  exact.
- Retention deletes whole closed segments.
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
never crosses two segments, and pruning by age deletes whole files. A writer keeps each metric's
last 15 minutes in memory, for live charts that shouldn't read the disk. Samples reach the disk
in blocks of 120, or sooner on `flush`. A reader in another process sees the blocks on disk; to
see the newest samples it would ask the writer over the API.

## Measurements

The benchmark is one device recording five metrics at 1 Hz for a simulated day (432,005 samples).
The metrics are `frames.fps` (60 with dips), `frames.long`, `cpu.pct` to 0.1 %, `mem.footprint`
drifting in 16 KiB pages, and `energy.w` to 0.01 W. Each round writes the day, queries it, then
opens a writer on a full hour's segment with half a frame on its end.

```bash
cargo run --release -p simee-core --example perf_bench 5
(cd "$(mktemp -d)" && python3 -I "$OLDPWD/docs/research/perf-store-sqlite.py" 3)   # the SQLite comparison
```

Run on 2026-11-29 on a Linux cloud VM (4 vCPU Intel Xeon @ 2.10 GHz). Each number is the median
of 5 rounds. The run skipped the quiet-host gate (docs/research/bench-protocol.md), so these
numbers guide the design and are not table rows for docs/benchmarks.md.

| Measure | Result |
| --- | --- |
| Write cost | 522 ns a sample, including block encoding, the file writes and the hourly rollups |
| Raw tier, one device-day | 1,453,622 bytes (3.4 bytes a sample) |
| 10 s tier, one device-day | 591,491 bytes |
| 1 min tier, one device-day | 94,507 bytes |
| Kept at the default retention (raw 24 h, 10 s 7 days, 1 min 90 days) | 13.45 MiB a device: under the 50 MB per device-month budget |
| Written in 30 days | 61.22 MiB a device, most of it raw samples that are pruned after 24 h |
| Query: 24 h of one metric at 10 s (8,640 points) | 3.57 ms |
| Query: 24 h of all five metrics at 10 s | 12.58 ms |
| Open a writer on a torn full-hour segment (scan, cut, reopen) | 0.16 ms |

Reading a metric checks each block's name before decoding it. Before that check, a 24 h query
for one metric took 9.4 ms, because it decoded the other four metrics' blocks too.

## Not yet

- No sampler writes the series yet. The always-on monitors are #665 (iOS) and #666 (Android),
  and the captures that add records are #668 and #669.
- The desktop's Performance pane needs the tabbed sidebar (#662).
- Another process can't yet ask the writer for its in-memory head over the API.
