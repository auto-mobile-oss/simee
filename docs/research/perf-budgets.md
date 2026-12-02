# Performance budgets and regression checks (#670)

`perf_check` holds a window of a device's recorded series (docs/research/perf-store.md) to a
budget, a saved baseline, or both. This page records how it decides that a window breaks a budget
or regressed, and why. The code is `crates/sim-core/src/perf/{budget,baseline,stats}.rs`, and the
API and budget format are in docs/api.md, "Budgets and regression checks".

## Decision

- **Absolute limits are judged on the window alone.** `frames.fps p50 >= 55` fails when the
  window's median is under 55. Each rule has its own severity, as Lighthouse CI's assertions have
  levels: `warning` reports, and `error` fails the check (a non-zero exit in CI). `fail_on` moves
  that line.
- **A regression against a baseline needs two gates.** The value must be past
  `factor × baseline` (the relative gate, by default 10% from the baseline), **and** its distance
  from the baseline must be at least 3 times the two windows' combined standard error (the noise
  gate). Perfherder, the Chromium perf dashboard and criterion.rs each require both a relative
  change and statistical evidence, for the same reason: either gate alone gives false alarms
  on noisy runs or misses small real changes.
- **The noise comes from the windows themselves, and from runs over time.** Each window's standard
  error for a statistic is the spread of that statistic over five equal chunks of the window,
  divided by √5. A baseline recorded again with a `weight` folds the new run in: each statistic
  becomes the weighted mean, and its noise becomes the standard deviation of the two-run mixture.
  The noise then grows by how far apart the runs were, which a single session can't show.
- **Only like with like is compared.** A baseline recorded for another app, a statistic read from
  raw samples against one read from rollups' means, or a host loaded (1-minute load over CPUs
  above 1.0) when the baseline was recorded or the check ran: each makes a baseline rule
  `not_evaluated` with the reason. A host-wide slowdown lowers every chunk of a window alike, so
  a window's own noise can't tell it from a regression. An absolute rule is still judged on a
  loaded host, and its breach says the host was loaded.
- **Too little data decides nothing.** A rule needs `min_samples` (10, two a chunk) samples, and a
  baseline rule needs a measured noise on both sides: unknown noise is `not_evaluated`, never
  zero. Percentiles, rates, `stddev` and `growth` read from rollups (windows older than raw
  retention) understate a tail, so they decide only when the caller passes `allow_inexact`.
- **A baseline learns across runs.** Re-recording an unexpired baseline needs `weight` (fold in)
  or `replace`, so one window never silently drops the run-to-run spread; until 3 runs are folded
  in, a check's `notes` say its noise is within-run only.
- **Baselines expire** (`ttl_d`, 30 days by default). An app changes, and an expired baseline is
  reported as `not_evaluated` with the reason, not trusted.
- **Never a silent pass.** A rule with no samples, a metric the other platform records
  (`native.android.*` on iOS) or a missing baseline is `not_evaluated` with its reason. A check in
  which no rule could be evaluated is `not_evaluated`, not passed (`simee perf check` exits 3).

## Options compared

| Approach | Good at | Weak at | Used here |
| --- | --- | --- | --- |
| Fixed thresholds (Lighthouse CI `maxNumericValue`, Android vitals' 16 ms and 700 ms frames, Apple's hitch-time ratio bands) | One run is enough. Easy to explain. | Misses a regression that stays under the line; on emulators it partly measures the host | Absolute limits |
| Baseline × multiplier (Perfherder's 2%, Chromium's 10% between medians, criterion's 1% noise threshold) | Catches relative drift cheaply | With few samples, noise alone passes 2–10% | The relative gate |
| Statistical tests (Welch's t, Mann-Whitney U, step fit, E-Divisive) | Controls false positives | Needs history: benchstat asks for at least 10 runs, Perfherder uses windows of 12 | A t-like noise gate, not a rank test |

A device session is one short window: a minute of 1 Hz samples, which are autocorrelated (one
janky animation spans several seconds). A rank test over those samples would treat them as
independent and call almost any difference significant. A test across sessions needs more runs
than a CI job has. So the noise gate is the t-like score above, and its estimate improves as runs
are folded into the baseline.

## Defaults

| Default | Value | Why |
| --- | --- | --- |
| Statistic when a rule names none | `p50` | Macrobenchmark reports the median of its runs and its docs tell readers to focus on it; Lighthouse CI aggregates by median |
| Severity when a rule names none | `error` | A budget line is a limit; a `warning` must be asked for |
| `fail_on` | `error` | Lighthouse CI's `error` fails the job, `warn` doesn't |
| Tolerance of baseline-only checks | 10% | The Chromium perf dashboard's `MIN_RELATIVE_CHANGE` |
| Noise score | 3 | Perfherder treats |t| < 3 as low confidence |
| Baseline TTL | 30 days | Long enough to span a release cycle; re-recording renews it |
| `min_samples` | 10 | Two points a chunk of the five the noise is measured from |
| Loaded host | Peak 1-minute load over CPUs in the window (`host.load_per_cpu`; the load at the call when none was sampled) above 1.0, `max_host_load` to change it. `simee serve` with `SIMEE_PERF_SAMPLE=on` records the series, one point a second per booted device (off by default; docs/api.md "Performance store"), so the window is judged however calm the host is later | More runnable tasks than CPUs: devices wait for a CPU (the benchmark gate, `scripts/bench/quiet.sh`, is stricter at 0.5 because it publishes numbers) |

## Sources

- Lighthouse CI assertions: levels `off`, `warn` (exit 0) and `error` (non-zero exit); `aggregationMethod`
  `median`, `optimistic`, `pessimistic`, `median-run`; `maxNumericValue`.
  https://github.com/GoogleChrome/lighthouse-ci/blob/main/docs/configuration.md
- Lighthouse 12 removed `budget.json` budgets ("remove budgets", #15950): assertions replace them.
  https://github.com/GoogleChrome/lighthouse/releases/tag/v12.0.0
- Jetpack Macrobenchmark metrics: `StartupTimingMetric` (min, median, max) and `FrameTimingMetric`
  (`frameDurationCpuMs`, `frameOverrunMs` at P50, P90, P95, P99).
  https://developer.android.com/topic/performance/benchmarking/macrobenchmark-metrics
- Benchmarking in CI: results are noisy, not pass/fail, and emulators are discouraged.
  https://developer.android.com/topic/performance/benchmarking/benchmarking-in-ci
- "Fighting regressions with Benchmarks in CI" (AndroidX): step fitting with 5 results either side
  of a change, and a threshold on step size over error.
  https://medium.com/androiddevelopers/fighting-regressions-with-benchmarks-in-ci-6ea9a14b5c71 ;
  Skia's step fit: https://pkg.go.dev/go.skia.org/infra/perf/go/stepfit
- Perfherder: a Welch-form t statistic with back windows of 12 to 24 and a fore window of 12,
  `t_threshold=7`, and a 2% regression threshold.
  https://github.com/mozilla/treeherder/blob/master/treeherder/perfalert/perfalert/__init__.py ,
  https://github.com/mozilla/treeherder/blob/master/treeherder/config/settings.py
- Chromium perf dashboard: `MIN_RELATIVE_CHANGE=0.1` between medians, plus steppiness,
  standard-deviation and Welch t-test filters.
  https://github.com/catapult-project/catapult/blob/main/dashboard/dashboard/find_change_points.py
- Daly et al., "Change Point Detection in Software Performance Testing" (E-Divisive means), ICPE 2020.
  https://arxiv.org/abs/2003.00584
- benchstat: Mann-Whitney U at α = 0.05, at least 10 runs recommended.
  https://pkg.go.dev/golang.org/x/perf/cmd/benchstat
- criterion.rs: `noise_threshold` 0.01 and `significance_level` 0.05, both required for a change.
  https://docs.rs/criterion/latest/criterion/struct.Criterion.html
- Android vitals' slow (over 16 ms) and frozen (over 700 ms) frames.
  https://developer.android.com/topic/performance/vitals/render
- Apple's hitch time ratio: under 5 ms/s good, 5–10 ms/s worth investigating, over 10 ms/s investigate now.
  https://developer.apple.com/videos/play/tech-talks/10855/

## Not yet

- **Live alerts in the desktop.** The rules running on the in-memory head, breach markers on the
  Performance pane's charts and a pass/fail line wait on that pane (#662). `budget::check` takes
  any `Series`, so the pane can call it with the writer's head.
- **The device check** in #670: a test app with a toggle that adds main-thread work, passing a
  55 fps budget with the toggle off and failing it with the toggle on, on an emu phone and an iOS
  simulator. The unit and API tests run the same budget against recorded fixtures of both cases.
  No device has been run.
- **Startup samples.** `startup.*` rules parse (in ms), but nothing records startup times yet
  (#166), so those rules are `not_evaluated`.
