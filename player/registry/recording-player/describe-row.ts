import { visible, type SelectedRow } from "@simee/player"

export interface RowText {
  title: string
  /** A short word beside the title, and whether it is bad news. */
  badge?: string
  bad?: boolean
  /** Longer text, as it was written. */
  body?: string
  fields: [name: string, value: string][]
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

/** An input, a change of the device, something an app did, a marker, or a row that a client wrote. */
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

/** A row in words. Change it for the rows your own tools write. */
export function describeRow({ track, json: row, tNs, endNs, summary }: SelectedRow): RowText {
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
