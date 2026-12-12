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
- It is cheap to write: under 1 µs a sample, rollups, compaction, syncs and pruning included (below).
- Recovery is simple. A file is frames back to back, so a torn write fails a frame's length or
  CRC check. Readers stop before that frame. A writer cuts the file back to the last whole frame
  before it appends.

| Option | Measured here | Not chosen because |
| --- | --- | --- |
| Own segments | 1.45 MB per device-day raw, under 1 µs a sample, 4.3 ms for 24 h at 10 s | — |
| SQLite (`rusqlite` bundled) | 8.6 MB per device-day raw (the same samples, Python's `sqlite3` 3.45.1, a `WITHOUT ROWID` table keyed by metric and time) | 5.9x the bytes, a C dependency and its build time. Its insert cost wasn't measured from Rust: the Python driver's 4.8 µs a sample includes the interpreter |
| `redb` | not measured | A new dependency, and a key-value shape for range scans. The segment files already meet the budget |

Rollups, retention and crash safety, which SQLite would have provided, are small here and tested:

- Rollups are computed from raw samples as each hour closes, so min, max, mean, p95 and count are
  exact.
- Retention deletes whole closed segments. A writer prunes its own device's series, and the
  records, by the host's clock when it opens and each time an hour closes. `perf_retention` prunes
  every device at once when it shortens one. `Store::commit_record` prunes the records after it
  adds one, so records stay inside `records_gb` with no sampler running. A failed prune is logged
  and recording goes on.
- A sample more than 60 s past the host's clock is refused (a µs time pushed as ms, a device's
  clock), so it can't close the hour being written early or prune by a time that hasn't come.
- A crash part way through closing an hour redoes the close on the next open: the rollups are
  appended twice, and reads drop the duplicate points by time, keeping the later copy. An hour
  closed twice (a clock stepped back into it) is merged with what its `.seg` already holds.
- A host clock stepped back by more than that 60 s, after the writer took samples from the hour it
  jumped to, doesn't wedge the writer until the clock catches up: its newest sample is further past
  the clock than a sample may be, so the next sample the clock allows closes that hour (its samples
  stay at their times, and are pruned when the clock reaches them and their retention passes), forgets
  the head and starts over. A writer that opens and finds an hour that starts past the clock closes
  it the same way. A step back of under 60 s is refused until the clock passes the last sample.
- A record bigger than `records_gb` is refused by `Store::commit_record` before anything is
  recorded; the prune would delete it as soon as it was added. A `push` that fails records nothing.
- The cache behind `perf_metrics` (a segment's summary, while its length is unchanged) is kept per
  device, and forgetting pruned files looks at the listing the call already made: no `stat` of
  other devices' files. Measured with `farm_scale_metrics_cost` (`cargo nextest run -p simee-core
  --run-ignored only farm_scale`, 100 closed 1 min segments a device, a debug build, a Linux VM):
  a cold call took 3.5 ms at 10 devices and 802 ms at 100 before, 4.2 ms and 3.8 ms after.

### What a crash can lose

- A SIGKILL loses each metric's samples still in memory: at most `FLUSH_MS` (10 s) of them,
  since a sample that old forces its (short) block out.
- A power loss can also lose the open hour's blocks the OS hadn't written yet: they aren't synced
  one by one, which would cost a sync a metric every 10 s.
- A closed hour is synced: its rollups, its rewritten `.seg`, and its directory after the old
  `.open` is removed.
- `retention.json`, each `manifest.json` and the index rewrite that a prune makes are replaced by
  a synced temporary file renamed over them, then the directory is synced. A power loss leaves
  the old file or the new one, never an empty index. Each line appended to the index is synced.

## Layout

```text
~/.simee/perf/                       ($SIMEE_PERF_DIR, else $SIMEE_STATE_DIR/perf;
                                      %LOCALAPPDATA%\simee\perf on Windows)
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
in blocks of 120, or on `flush`, or once a block's first sample is 10 s older than the newest
sample of any metric (checked on every push, so a metric pushed rarely is written too). A reader
in another process sees the blocks on disk, so while samples arrive it trails the writer by at
most 10 s plus the interval between samples. The process that owns the writer merges the writer's
head into its own queries, so it sees every sample. A closed hour is
rewritten as full blocks, so the short blocks cost bytes only while their hour is open. A query
answered by the 10 s or 1 min tier rolls the hour not yet closed up from its raw samples, so a
24 h chart's last hour is never blank.

A record's `kind` is one of `sim_core::perf::record::KINDS`: capture artifacts (`trace`, `hprof`,
`memgraph`), detailed events (`long_frames`, `hang`, `app_death`, `audit`, `budget_breach`), and
measurements whose result is the artifact (`ui_updates`: one window's JSON answer, added with
`Store::commit_artifact`, which writes the artifact and commits it or leaves nothing). A commit of
any other kind is refused.

The store is private: its directories are made 0700, or repaired to 0700 when they exist looser,
and its files 0600, since records hold heap dumps and traces. A record's `path` must be one plain
file name. That is checked when the record is committed and again when its index line is read.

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
| Write cost | 846 to 943 ns a sample across three runs, including block encoding, the file writes, the hourly rollups, rewriting each closed hour as full blocks, the syncs, and pruning |
| Raw tier, one device-day | 1,453,622 bytes (3.4 bytes a sample) |
| 10 s tier, one device-day | 591,491 bytes |
| 1 min tier, one device-day | 94,507 bytes |
| Kept at the default retention (raw 24 h, 10 s 7 days, 1 min 90 days) | 13.45 MiB a device nominally. Pruning deletes whole files, so a file is kept up to its span past its retention (25 h, 8 days, 97 days): 14.70 MiB at most. Both are under the 50 MB per device-month budget |
| Written in 30 days | 61.22 MiB a device, most of it raw samples that are pruned after 24 h, so at most 14.70 MiB is on disk at once |
| Query: 24 h of one metric at 10 s (8,640 points) | 4.30 ms |
| Query: 24 h of all five metrics at 10 s | 13.95 ms |
| Open a writer on a torn full-hour segment (scan, cut, reopen) | 0.24 ms |

Reading a metric checks each block's name before decoding it. Before that check, a 24 h query
for one metric took 9.4 ms, because it decoded the other four metrics' blocks too. `perf_metrics`
reads each block's header (its metric, count and first time) and decodes only the last block of
each metric in a segment, and keeps each file's summary in memory while its length is unchanged.
Before the review fixes, writes cost 522 ns a sample, without the syncs, the rewrite of each
closed hour or pruning. The host is noisy: the same code measured 751 and 827 ns on two runs.

## Not yet

- No sampler writes the series yet. The always-on monitors are #665 (iOS) and #666 (Android),
  and the captures that add records are #668 and #669.
- The desktop's Performance pane needs the tabbed sidebar (#662).
- Another process can't yet ask the writer for its in-memory head over the API. It sees the
  blocks on disk, which trail the writer by at most 10 s plus a sample interval. One process per
  host owns the writers: the `simee serve` that runs the samplers (#665, #666).
- The `.open` hour of a device that never gets a writer again is never closed or pruned (one
  hour of raw samples). A crash inside a file replace leaves a `.<name>.tmp` beside it, which
  pruning doesn't remove.
