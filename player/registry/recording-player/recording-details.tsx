"use client"

import * as React from "react"
import type { Player } from "@simee/player"
import { useTick } from "@simee/player/react"
import { ChevronLeftIcon, ChevronRightIcon, XIcon } from "lucide-react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

import { describeRow } from "./describe-row"
import { clock, usePlayerValue } from "./use-recording"

const TRACKS: Record<string, string> = {
  input: "Input",
  device: "Device",
  app: "App",
  marker: "Marker",
  network: "Request",
  logs: "Log line",
  signposts: "Signpost",
  perf: "Sample",
  attachments: "Attachment",
}

/** How the device is held at the playhead, and the row that is selected. */
export function RecordingDetails({ player, className }: { player: Player | null; className?: string }) {
  const selected = usePlayerValue(player, (s) => s.selected)
  const row = selected && describeRow(selected)
  const go = (by: number) => selected && player?.select({ track: selected.track, row: selected.row + by })
  return (
    <aside aria-label="Details" data-slot="recording-details" className={cn("flex min-h-0 flex-col overflow-hidden rounded-lg border", className)}>
      <DeviceNow player={player} />
      {selected && row ? (
        <>
          <div className="flex items-center border-b py-1 pr-1 pl-4">
            <span className="flex-1 truncate text-xs text-muted-foreground tabular-nums">
              {TRACKS[selected.track] ?? "Row"} {(selected.row + 1).toLocaleString("en-US")} of {selected.count.toLocaleString("en-US")}
            </span>
            <Button variant="ghost" size="icon-sm" aria-label="Row before" disabled={selected.row === 0} onClick={() => go(-1)}>
              <ChevronLeftIcon />
            </Button>
            <Button variant="ghost" size="icon-sm" aria-label="Row after" disabled={selected.row + 1 >= selected.count} onClick={() => go(1)}>
              <ChevronRightIcon />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Close the row"
              onClick={() => {
                player?.select(null)
                // The button goes away under the focus.
                player?.stage.focus({ preventScroll: true })
              }}
            >
              <XIcon />
            </Button>
          </div>
          {/* Native scrolling: Radix's scroll area adds a style element. It is focusable for the keys that scroll. */}
          <div
            key={`${selected.track} ${selected.row}`}
            tabIndex={0}
            role="group"
            aria-label="The row"
            data-scrolls=""
            className="min-h-0 flex-1 overflow-y-auto outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:ring-inset"
          >
            <div className="flex flex-col gap-3 p-4 text-sm">
              <div className="flex items-start justify-between gap-2">
                <h3 className="min-w-0 font-medium break-words">{row.title}</h3>
                {row.badge && <Badge variant={row.bad ? "destructive" : "secondary"}>{row.badge}</Badge>}
              </div>
              {row.body && (
                <p className="rounded-md bg-muted px-3 py-2 font-mono text-xs [overflow-wrap:anywhere] whitespace-pre-wrap">{row.body}</p>
              )}
              <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5">
                {[["At", clock(selected.tNs)], ...row.fields].map(([name, value], i) => (
                  <React.Fragment key={i}>
                    <dt className="max-w-40 truncate text-muted-foreground">{name}</dt>
                    <dd className="text-right [overflow-wrap:anywhere] tabular-nums">{value}</dd>
                  </React.Fragment>
                ))}
              </dl>
            </div>
          </div>
        </>
      ) : (
        <p className="p-4 text-sm text-muted-foreground">Choose something on the timeline to read it here.</p>
      )}
      <p role="status" className="sr-only">
        {row && [row.title, row.badge, row.body].filter(Boolean).join(", ")}
      </p>
    </aside>
  )
}

const FACTS = ["Posture", "Hinge", "Screen"]

/** Written by hand, in every frame of a fold. Not there for a recording that doesn't say how the device was held. */
function DeviceNow({ player }: { player: Player | null }) {
  const box = React.useRef<HTMLDListElement>(null)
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
