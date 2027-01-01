"use client"

import * as React from "react"
import { visible, type Player, type SelectedRow } from "@simee/player"
import { useTick } from "@simee/player/react"
import { ChevronLeftIcon, ChevronRightIcon, LockIcon, XIcon } from "lucide-react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

import { describeRow } from "./describe-row"
import { IconButton } from "./recording-button"
import { clock, usePlayerValue } from "./use-recording"

const TRACKS = new Map([
  ["input", "Input"],
  ["device", "Device"],
  ["app", "App"],
  ["marker", "Marker"],
  ["network", "Request"],
  ["logs", "Log line"],
  ["signposts", "Signpost"],
  ["perf", "Sample"],
  ["attachments", "Attachment"],
])

/** The clients' rows that were open in a player, by track and `id`: the player finds a row by its number only. */
const opened = new WeakMap<Player, Map<string, { row: number; title: string }>>()
const nameOf = (track: string, id: string) => JSON.stringify([track, id])

/** How the device is held at the playhead, and the row that is selected. */
export function RecordingDetails({ player, className }: { player: Player | null; className?: string }) {
  const selected = usePlayerValue(player, (s) => s.selected)
  const lane = usePlayerValue(player, (s) => s.lanes.find((l) => l.name === s.selected?.track)?.label)
  const which = selected && `${selected.track} ${selected.row}`
  // The same element for every row, so that it keeps the focus; each row is read from its top.
  const scroll = React.useRef<HTMLDivElement>(null)
  React.useEffect(() => {
    if (scroll.current) scroll.current.scrollTop = 0
  }, [which])
  /** The row that was asked for by its `id`, and the one to go back to. */
  const asked = React.useRef<{ id: string; row: number; from: number } | null>(null)
  React.useEffect(() => {
    if (!player || !selected) return
    const rows = opened.get(player) ?? new Map<string, { row: number; title: string }>()
    opened.set(player, rows)
    const wanted = asked.current
    asked.current = null
    if (wanted && selected.row === wanted.row && selected.client?.id !== wanted.id) {
      // A recording that was read again has another row there.
      rows.delete(nameOf(selected.track, wanted.id))
      player.select({ track: selected.track, row: wanted.from })
    } else if (selected.client?.id) {
      rows.set(nameOf(selected.track, selected.client.id), { row: selected.row, title: selected.summary })
    }
  }, [player, selected])
  const open = (id: string) => {
    const known = player && selected && opened.get(player)?.get(nameOf(selected.track, id))
    if (!known) return
    asked.current = { id, row: known.row, from: selected.row }
    // The button goes away under the focus.
    scroll.current?.focus({ preventScroll: true })
    player.select({ track: selected.track, row: known.row })
  }
  const go = (by: number) => selected && player?.select({ track: selected.track, row: selected.row + by })
  return (
    <aside aria-label="Details" data-slot="recording-details" className={cn("flex min-h-0 flex-col overflow-hidden rounded-lg border", className)}>
      <DeviceNow player={player} />
      {selected ? (
        <>
          <div className="flex items-center border-b py-1 ps-4 pe-1">
            <span className="flex-1 truncate text-xs text-muted-foreground tabular-nums">
              {TRACKS.get(selected.track) ?? `${lane ?? "Row"}:`} {(selected.row + 1).toLocaleString("en-US")} of {selected.count.toLocaleString("en-US")}
            </span>
            <IconButton label="Row before" keys="↑" off={selected.row === 0} onPress={() => go(-1)}>
              <ChevronLeftIcon className="rtl:rotate-180" />
            </IconButton>
            <IconButton label="Row after" keys="↓" off={selected.row + 1 >= selected.count} onPress={() => go(1)}>
              <ChevronRightIcon className="rtl:rotate-180" />
            </IconButton>
            <IconButton
              label="Close the row"
              keys="Esc"
              onPress={() => {
                // The button goes away under the focus.
                player?.stage.focus({ preventScroll: true })
                player?.select(null)
              }}
            >
              <XIcon />
            </IconButton>
          </div>
          {/* Native scrolling: Radix's scroll area adds a style element. It is focusable for the keys that scroll. */}
          <div
            ref={scroll}
            tabIndex={0}
            role="group"
            aria-label="The row"
            data-scrolls=""
            className="min-h-0 flex-1 overflow-y-auto outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:ring-inset"
          >
            <RowGuard key={which}>
              <Row selected={selected} parentTitle={(id) => player && opened.get(player)?.get(nameOf(selected.track, id))?.title} onParent={open} />
            </RowGuard>
          </div>
        </>
      ) : (
        <p className="p-4 text-sm text-muted-foreground">Choose something on the timeline to read it here.</p>
      )}
      <p role="status" className="sr-only">
        {selected && said(selected)}
      </p>
    </aside>
  )
}

interface RowProps {
  selected: SelectedRow
  /** What the row with this `id` is called, when it is known where it is. */
  parentTitle: (id: string) => string | null | undefined
  onParent: (id: string) => void
}

const BOX = "rounded-md bg-muted px-3 py-2 font-mono text-xs [overflow-wrap:anywhere] whitespace-pre-wrap"

function Row({ selected, parentTitle, onParent }: RowProps) {
  const { title, badge, bad, body, fields, blocks = [], parent, note } = React.useMemo(() => describeRow(selected), [selected])
  const above = parent === undefined ? undefined : parentTitle(parent)
  return (
    <div className="flex flex-col gap-3 p-4 text-sm">
      <div className="flex items-start justify-between gap-2">
        <h3 dir="auto" className="min-w-0 font-medium break-words">
          <Long text={title} most={200} />
        </h3>
        {badge && <Badge variant={bad ? "destructive" : "secondary"}>{badge}</Badge>}
      </div>
      {body && (
        <div dir="auto" className={BOX}>
          <Long text={body} />
        </div>
      )}
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5">
        {[["At", clock(selected.tNs)], ...fields].map(([name, value], i) => (
          <React.Fragment key={i}>
            <dt className="max-w-40 truncate text-muted-foreground">{name}</dt>
            <dd dir="auto" className="text-end [overflow-wrap:anywhere] tabular-nums">
              <Long text={value} />
            </dd>
          </React.Fragment>
        ))}
        {parent !== undefined && (
          <>
            <dt className="text-muted-foreground">Part of</dt>
            <dd dir="auto" className="min-w-0 text-end [overflow-wrap:anywhere]">
              {above ? (
                <button
                  type="button"
                  onClick={() => onParent(parent)}
                  className="max-w-full truncate rounded-sm underline underline-offset-4 outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50"
                >
                  {above}
                </button>
              ) : (
                <Long text={visible(parent)} />
              )}
            </dd>
          </>
        )}
      </dl>
      {blocks.map(([name, value]) => (
        <section key={name} aria-label={name} className="flex flex-col gap-1">
          <h4 className="text-xs text-muted-foreground">{name}</h4>
          <div dir="auto" className={cn(BOX, name === "Error" && "text-destructive")}>
            <Long text={value} />
          </div>
        </section>
      ))}
      {note && (
        <p className="flex gap-2 text-xs text-muted-foreground">
          <LockIcon className="mt-px size-3.5 shrink-0" />
          <span className="min-w-0 [overflow-wrap:anywhere]">{note}</span>
        </p>
      )}
    </div>
  )
}

const LINES = 12

/** The start of a text that would fill the panel, and a button for the rest of it. */
function Long({ text, most = 600 }: { text: string; most?: number }) {
  const [all, setAll] = React.useState(false)
  // Never half of a character that takes two places.
  const start = text.slice(0, most).split("\n").slice(0, LINES).join("\n").replace(/[\ud800-\udbff]$/, "")
  if (start.length === text.length) return text
  return (
    <>
      {all ? text : `${start}…`}
      <Button variant="ghost" size="sm" aria-expanded={all} onClick={() => setAll(!all)} className="mt-1 -ml-2 flex h-7 px-2 font-sans text-xs">
        {all ? "Show less" : `Show all ${text.length.toLocaleString("en-US")} characters`}
      </Button>
    </>
  )
}

/** A row is what some app or tool wrote: one that can't be shown says so, and the player around it stays. */
class RowGuard extends React.Component<{ children: React.ReactNode }, { failed: boolean }> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  render() {
    if (this.state.failed) return <p className="p-4 text-sm text-muted-foreground">This row can’t be shown.</p>
    return this.props.children
  }
}

const SAID = 80

/** What a screen reader hears when a row opens: not all of a long log line. */
function said(selected: SelectedRow): string {
  try {
    const { title, badge, body } = describeRow(selected)
    return [title, badge, body].flatMap((s) => (s ? [s.length > SAID ? `${s.slice(0, SAID)}…` : s] : [])).join(", ")
  } catch {
    return "This row can’t be shown"
  }
}

const FACTS = ["Posture", "Hinge", "Screen"]

/** Written by hand, in every frame of a fold. Not there for a recording that doesn't say how the device was held. */
function DeviceNow({ player }: { player: Player | null }) {
  const box = React.useRef<HTMLDListElement>(null)
  // Another recording has another device.
  React.useEffect(() => {
    if (box.current) box.current.hidden = true
  }, [player])
  useTick(player, ({ device }) => {
    const el = box.current
    if (!el) return
    el.hidden = !device
    if (!device) return
    const words = (s: string | null) => (s ? s.charAt(0).toUpperCase() + s.slice(1).replaceAll("_", " ") : "–")
    const now = [words(device.posture), device.angle === null ? "–" : `${Math.round(device.angle)}°`, words(device.display)]
    el.querySelectorAll("dd").forEach((dd, i) => {
      if (dd.textContent !== now[i]) dd.textContent = now[i]
    })
  })
  return (
    <dl ref={box} hidden className="grid shrink-0 grid-cols-3 border-b px-4 py-3 text-sm">
      {FACTS.map((name) => (
        <div key={name}>
          <dt className="text-xs text-muted-foreground">{name}</dt>
          <dd className="font-medium tabular-nums">–</dd>
        </div>
      ))}
    </dl>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
