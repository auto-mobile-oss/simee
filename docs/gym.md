# Agent gym tasks

A gym task is one YAML file: what the agent is asked, how the device starts, how long the agent has
and how success is decided. `sim_core::gym::task` parses and validates it with no device; every
error names the line and column it is about. Design and the reasons for the shape:
[research/agent-gym.md](research/agent-gym.md) (epic #2567).

```yaml
id: sms_send_message                 # lowercase letters, digits, _ and -
platforms: [android, ios]            # at least one
requirements: {platform: android, api: 36, form_factor: phone}   # optional
params:                              # drawn from the episode's seed
  contact: {kind: person_name}       # {contact} is the name, {contact.phone} the number
  body: {kind: sentence, words: [3, 8]}
goal: "Send {contact} the message '{body}'."
fixture:
  base: golden                       # golden (default) | current | snapshot:<name>
  apps: [bundles/messages.simee-app] # app_import bundles
  steps:                             # method calls run before the agent starts
    - {method: launch, bundle_id: com.example.messages, restart: true}
budget: {steps: 30, seconds: 300}
success:                             # at least one; every check must pass
  - db: {bundle_id: com.example.messages, path: databases/messages.db,
         sql: "select count(*) from msg where addr=? and body=?",
         params: ["{contact.phone}", "{body}"], expect: 1}
precondition:                        # same checks; they must hold before the agent starts
  - foreground: {bundle_id: com.example.messages}
reset: journal                       # journal (default) | clean_apps | baseline | destroy
```

Parameter kinds: `person_name`, `sentence` (`words: [min, max]`, default 3 to 8), `int`
(`range: [lo, hi]`) and `choice` (`values`). `Params::generate(task, seed)` draws them with a fixed
generator, so the same task and seed give the same values in every process; a parameter's stream
depends only on the seed and its name. Placeholders are `{name}` and `{name.field}`; `{{` and `}}`
are literal braces. A placeholder naming no parameter is an error at parse time.

## Checks

Each check is an object with one key, its kind. Every kind maps to an existing read-only method.

| Kind | Fields | Reads |
| --- | --- | --- |
| `db` | `bundle_id`, `path`, `sql`, `params`?, `expect` | `db_query` |
| `prefs` | `bundle_id`, `file`?, `key`, `expect` | `prefs_read` |
| `file` | `bundle_id`, `path`, `contains`? | `containers`, `read` |
| `observe` | `text`? and/or `content_desc`? | `observe` |
| `foreground` | `bundle_id`, `activity`? | `apps` |
| `log` | `pattern`, `tag`? | `logs` |
| `network` | `host`, `method`?, `path`? | `network_flows` |
| `answer` | exactly one of `equals`, `matches` | the agent's final text |
| `judge` | `rubric` | an LLM; reported apart from the rest |

Unknown keys are errors. `requirements.form_factor` is a form factor name, checked with `Kind::new` against each listed platform. Caps: a sentence has at most 100 words, a task 64 parameters, a choice 1000 values and 100 checks.

### Running the checks: `gym_check`

`gym_check` (#2563) runs a task's checks against a device and scores them. It is read only: each
check reads through an existing read method, so it cannot change what it is judging. One thing it
starts: an `observe` check starts the device's UI reader when it isn't up (a cold start takes up to
about 35 s, and on Android the reader holds the device's one UiAutomation connection). `gym_check`
stops a reader it started when the checks are done (`reader_stopped: true`) and leaves one that was
already up. That is why it is a long-running method for MCP clients (a task, not an inline call).

```
simee call gym_check '{"task": "/abs/sms_send_message.yaml", "seed": 7, "device": "emulator-5554", "since": 1765400000000}'
simee call gym_check '{"checks": [{"foreground": {"bundle_id": "com.android.settings"}}]}'
```

Give `task` (an absolute path; its `success` checks, or its `precondition` ones with
`which: "precondition"`) or `checks` (a list of `{kind: {…}}` objects). `seed` draws the task's
parameters as an episode does; `params` replays the ones a result recorded, so a failure checks the
same texts again. `answer` is the agent's final text for an `answer` check; `since` (Unix ms) keeps
`log` lines and `network` flows from before the episode out of the result.

| Check | Passes when | Reads |
| --- | --- | --- |
| `db` | `expect` matches the query's rows: a scalar is the first column of the first row, a list is the first row, a list of lists is every row, `null` is no rows. A number matches a text that reads as it | `db_query` |
| `prefs` | the key's typed `value` equals `expect`, in the store `file` names or in any | `prefs_read` |
| `file` | the file is in the app's container, and holds `contains` when given (bytes too, for a binary file) | `containers`, `read` |
| `observe` | one node shows `text` (its label, value or native text) and/or `content_desc`, each as a whole | `observe` |
| `foreground` | the app in front is `bundle_id`, and its activity is `activity` (`.Main` or `Main` match `com.x.Main`) | `foreground` |
| `log` | a log line matches the regular expression `pattern` (and holds `tag`) | `logs` |
| `network` | a flow went to `host` (case-insensitive), with `method` and `path` (query ignored; a trailing `*` is a prefix) when given | `network_flows` |
| `answer` | the final text equals `equals` (trimmed) or matches `matches` | the `answer` parameter |
| `judge` | not run: reported as `judge` and left out of the score | none |

Each result's `status` is `pass`, `fail`, `error` or `judge`. `error` means the state could not be
read (an app that isn't installed, a method that refused): it earns no credit, and tells a broken
environment apart from an agent that got it wrong. `score` is the fraction of scored checks that
passed (the reward) and `pass` is whether all did (the evaluation metric). `observe`, `foreground`,
`network_flows` and an iOS app's container are read once per call, so one call's checks agree.

**`db` as root.** `db_query` reaches an Android app's database as the app, through `run-as`, which
needs a debuggable build. When that is refused, `gym_check` runs the same query as root (adbd's own
root or `su 0`, never `adb root`) and says `via: "root"` on the result; `root: false` turns the
fallback off. The root read is `db_query {root: true}`: it copies the database and its WAL into
`/data/local/tmp` and queries the copy, so root never opens the app's own files. It needs an image
with root (google_apis or userdebug, not a Play Store image); without one the check is an `error`
that says so. This path has unit tests with a fake guest only; the device test is ignored (below).

Reliability: `apps/simee/tests/e2e_android.rs`'s `gym_check_gives_one_verdict_for_one_state_20_times`
(ignored; needs a running AVD) checks one state 20 times and fails on any disagreement. No number is
published for it yet (`docs/benchmarks.md` has none).

A replayed episode: `Params::from_json` takes the `params` an episode recorded and renders the same texts. Fixture steps are a method name plus its arguments; the plan format
(#2467) will run them through the dispatcher once it exists.
