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

A replayed episode: `Params::from_json` takes the `params` an episode recorded and renders the same texts. Fixture steps are a method name plus its arguments; the plan format
(#2467) will run them through the dispatcher once it exists.
