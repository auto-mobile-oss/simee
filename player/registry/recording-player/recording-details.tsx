"use client"

import * as React from "react"
import type { Player, SelectedRow } from "@simee/player"
import { useTick } from "@simee/player/react"
import { ChevronLeftIcon, ChevronRightIcon, XIcon } from "lucide-react"

import { Badge } from "@/components/ui/badge"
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
              <Row selected={selected} />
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

function Row({ selected }: { selected: SelectedRow }) {
  const { title, badge, bad, body, fields } = describeRow(selected)
  return (
    <div className="flex flex-col gap-3 p-4 text-sm">
      <div className="flex items-start justify-between gap-2">
        <h3 dir="auto" className="min-w-0 font-medium break-words">
          {title}
        </h3>
        {badge && <Badge variant={bad ? "destructive" : "secondary"}>{badge}</Badge>}
      </div>
      {body && (
        <p dir="auto" className="rounded-md bg-muted px-3 py-2 font-mono text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">
          {body}
        </p>
      )}
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5">
        {[["At", clock(selected.tNs)], ...fields].map(([name, value], i) => (
          <React.Fragment key={i}>
            <dt className="max-w-40 truncate text-muted-foreground">{name}</dt>
            <dd dir="auto" className="text-end [overflow-wrap:anywhere] tabular-nums">
              {value}
            </dd>
          </React.Fragment>
        ))}
      </dl>
    </div>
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
    return [title, badge, body && body.length > SAID ? `${body.slice(0, SAID)}…` : body].filter(Boolean).join(", ")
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
  // From when its rows are read: the player's first tick after that comes only with a move of the playhead.
  const ready = usePlayerValue(player, (s) => s.status) === "ready"
  useTick(ready ? player : null, ({ device }) => {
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
