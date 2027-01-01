import { visible, type ClientRow, type SelectedRow } from "@simee/player"

import { clock } from "./use-recording"

export interface RowText {
  title: string
  /** A short word beside the title, and whether it is bad news. */
  badge?: string
  bad?: boolean
  /** Longer text, as it was written. */
  body?: string
  fields: [name: string, value: string][]
  /** Longer texts with a name: what a call was given, and what came of it. */
  blocks?: [name: string, value: string][]
  /** The `id` of the client's row that this one is in. */
  parent?: string
  /** About the row, in the page's own words. */
  note?: string
}

type Row = Record<string, unknown>

// Maps, not plain objects: a recorded `__proto__` would find something in one of those.
const LEVELS = new Map([["V", "Verbose"], ["D", "Debug"], ["I", "Info"], ["W", "Warning"], ["E", "Error"], ["F", "Fatal"]])
const METRICS = new Map([
  ["frames.fps", "Frames a second"],
  ["frames.long", "Long frames"],
  ["cpu.pct", "CPU"],
  ["mem.footprint", "Memory"],
])

/** Every text of a recording goes through `visible`: the recorded app wrote it. */
function text(v: unknown): string {
  if (typeof v === "string") return visible(v)
  if (typeof v === "number") return v.toLocaleString("en-US")
  return v === undefined || v === null ? "" : visible(JSON.stringify(v))
}

function words(s: string): string {
  const plain = visible(s).replaceAll("_", " ")
  return plain.charAt(0).toUpperCase() + plain.slice(1)
}

export function duration(ns: number): string {
  if (ns >= 1e9) return `${(ns / 1e9).toFixed(2)} s`
  return `${(ns / 1e6).toFixed(ns < 1e7 ? 1 : 0)} ms`
}

function size(bytes: number): string {
  if (bytes >= 2 ** 20) return `${(bytes / 2 ** 20).toFixed(1)} MB`
  return bytes >= 1024 ? `${(bytes / 1024).toFixed(1)} KB` : `${bytes} B`
}

const number = (v: unknown) => (typeof v === "number" ? v : undefined)

/** What an object holds, under the names that it was recorded with. */
function entries(v: unknown, leave: string[] = []): RowText["fields"] {
  if (v === null || typeof v !== "object") return []
  return Object.entries(v)
    .filter(([k]) => !leave.includes(k))
    .map(([k, one]) => [visible(k), one === null ? "null" : text(one)])
}

function field(name: string, v: unknown, write: (v: never) => string = text): RowText["fields"] {
  return v === undefined || v === null || v === "" ? [] : [[name, write(v as never)]]
}

function request(row: Row): RowText {
  const status = number(row.status)
  const [start, end, first] = [number(row.t), number(row.end), number(row.ttfb_ms)]
  return {
    title: text(row.method) || "Request",
    badge: status === undefined ? "No response" : String(status),
    bad: status === undefined || status >= 400,
    body: text(row.url),
    fields: [
      ...field("Took", start !== undefined && end !== undefined ? Math.max(0, end - start) : undefined, duration),
      ...field("First byte", first === undefined ? undefined : first * 1e6, duration),
      ...field("Received", number(row.bytes_in), size),
      ...field("Sent", number(row.bytes_out), size),
      ...field("Protocol", row.http_version),
      ...entries(row.headers),
    ],
  }
}

function sample(row: Row): RowText {
  const metric = text(row.m)
  const v = number(row.v)
  const value = v === undefined ? text(row.v) : metric === "mem.footprint" ? size(v) : metric === "cpu.pct" ? `${text(v)}%` : text(v)
  return { title: METRICS.get(metric) ?? metric, fields: [["Value", value]] }
}

/** An input, a change of the device, something an app did, or a marker. */
function event(row: Row, summary: string): RowText {
  const args = row.args !== null && typeof row.args === "object" && !Array.isArray(row.args) ? (row.args as Row) : {}
  const label = row.track === "marker" ? args.label : (row.title ?? row.label)
  const kind = row.type ?? row.kind
  const failed = row.ok === false
  return {
    title: label ? text(label) : kind ? words(text(kind)) : summary || "Row",
    badge: failed ? "Failed" : undefined,
    bad: failed,
    body: text(row.body) || undefined,
    fields: [
      ...entries(args, ["label", "device"]),
      ...field("Error", row.error),
      ...field("Took", number(row.d), duration),
      ...field("From", row.src ?? row.source),
    ],
  }
}

const KINDS = new Map([["text", "Message"], ["log", "Log line"], ["point", "Point"], ["span", "Span"], ["call", "Call"]])
/** What `client` has a place for; whatever else a row has is shown under its own name. */
const KNOWN = ["t", "kind", "id", "parent", "d", "open", "title", "role", "level", "source", "body", "ok", "args", "result", "error", "data", "at", "redacted"]

/** A text as it is, anything else as JSON over several lines. */
function block(name: string, v: unknown): RowText["fields"] {
  return v === undefined || v === "" ? [] : [[name, typeof v === "string" ? visible(v) : visible(JSON.stringify(v, null, 2))]]
}

/** `/args/text` as `args › text`. */
const place = (pointer: string) => pointer.split("/").slice(1).map((s) => visible(s.replaceAll("~1", "/").replaceAll("~0", "~"))).join(" › ")

/** A row that the program driving the device wrote: a message, a call to a tool, a test's step. */
function client(row: ClientRow, tNs: number): RowText {
  const kind = KINDS.get(row.kind) ?? (words(text(row.kind)) || "Row")
  const title = text(row.title) || (row.role ? words(text(row.role)) : kind)
  const state = row.ok === false || row.error !== undefined ? "Failed" : row.open ? "Still open" : row.ok ? "OK" : undefined
  const level = row.level ? words(text(row.level)) : undefined
  const masked = Array.isArray(row.redacted) ? row.redacted.map(String) : []
  return {
    title,
    badge: state ?? level,
    bad: state ? state === "Failed" : /^(error|fatal)$/i.test(level ?? ""),
    body: text(row.body) || undefined,
    fields: [
      ...field("Took", number(row.d), duration),
      // It came late, or its time was past the recording's end.
      ...field("Written", Math.abs(row.t - tNs) >= 1e7 ? row.t : undefined, clock),
      ...field("Kind", title === kind ? undefined : kind),
      ...field("Role", title === words(text(row.role)) ? undefined : row.role),
      ...field("Level", state ? level : undefined),
      ...field("From", row.source),
      ...field("ID", row.id),
      ...entries(row, KNOWN),
    ],
    blocks: [...block("Error", row.error), ...block("Arguments", row.args), ...block("Result", row.result), ...block("Data", row.data)],
    parent: typeof row.parent === "string" ? row.parent : undefined,
    note: masked.length > 0 ? `Marked as secret and never recorded: ${masked.map(place).join(", ")}` : undefined,
  }
}

/** A row in words. Change it for the rows your own tools write. */
export function describeRow({ track, json: row, client: own, tNs, endNs, summary }: SelectedRow): RowText {
  if (own) return client(own, tNs)
  const took = field("Took", endNs === null ? undefined : endNs - tNs, duration)
  switch (track) {
    case "logs":
      return {
        title: text(row.tag) || "Log line",
        badge: LEVELS.get(text(row.lvl)) ?? text(row.lvl),
        bad: row.lvl === "E" || row.lvl === "F",
        body: text(row.msg),
        fields: field("Process", row.pid, String),
      }
    case "network":
      return request(row)
    case "perf":
      return sample(row)
    case "signposts":
      return {
        title: text(row.name) || "Signpost",
        fields: [...field("Category", row.category), ...took, ...field("Process", row.pid, String)],
      }
    case "attachments":
      return {
        title: text(row.name) || "Attachment",
        fields: [...field("Kind", row.kind), ...field("Covers", endNs === null ? undefined : endNs - tNs, duration), ...field("File", row.path)],
      }
    default:
      return event(row, summary)
  }
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
