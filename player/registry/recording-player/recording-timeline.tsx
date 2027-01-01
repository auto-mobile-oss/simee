"use client"

import * as React from "react"
import { visible, type LaneInfo, type Player, type PlayerState, type Track } from "@simee/player"
import { ListFilterIcon, MaximizeIcon, ZoomInIcon, ZoomOutIcon } from "lucide-react"

import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { Skeleton } from "@/components/ui/skeleton"
import { cn } from "@/lib/utils"

import { IconButton, menuButton } from "./recording-button"
import { RecordingRange } from "./recording-range"
import { MenuCheckboxItem } from "./recording-ui"
import { clock, PlayerElement, usePlayerValue } from "./use-recording"

/** Every track over time, with the names of its lanes and its toolbar. */
export function RecordingTimeline({ player, className }: { player: Player | null; className?: string }) {
  const status = usePlayerValue(player, (s) => s.status) ?? "loading"
  const lanes = usePlayerValue(player, (s) => s.lanes) ?? []
  const [hidden, setHidden] = React.useState<string[]>([])
  // What was hidden stays hidden in the next recording.
  React.useEffect(() => player?.hideLanes(hidden), [player, hidden])
  const show = (name: string, on: boolean) => setHidden((all) => [...all.filter((n) => n !== name), ...(on ? [] : [name])])

  const ruler = usePlayerValue(player, (s) => s.ruler) ?? 0
  const gap = usePlayerValue(player, (s) => s.laneGap) ?? 0
  const drawn = lanes.flatMap((l) => (l.place ? [{ lane: l, ...l.place }] : []))
  // The lines between the lanes are in the middle of the gaps between them, the first under the ruler.
  const placeOf = (y: number, height: number) => {
    const top = Math.max(ruler, y - gap / 2)
    return { top, height: y + height + gap / 2 - top }
  }
  return (
    <section aria-label="Timeline" data-slot="recording-timeline" className={cn("overflow-hidden rounded-lg border", className)}>
      <div className="flex flex-wrap items-center gap-x-1 border-b py-1 ps-3 pe-1">
        <h3 className="text-sm font-medium">Timeline</h3>
        <SpanText player={player} />
        <div className="ms-auto flex flex-wrap items-center justify-end gap-x-1">
          <RecordingRange player={player} />
          <LaneMenu lanes={lanes.filter((l) => l.place || hidden.includes(l.name))} hidden={hidden} show={show} />
          <ZoomButtons player={player} />
        </div>
      </div>
      {status === "loading" ? (
        <div aria-hidden className="flex h-72 flex-col justify-around p-3">
          {["w-11/12", "w-3/4", "w-5/6", "w-2/3", "w-4/5", "w-3/5", "w-3/4"].map((w, i) => (
            <Skeleton key={i} className={cn("h-3.5 motion-reduce:animate-none", w)} />
          ))}
        </div>
      ) : (
        <div className="flex">
          <div className="relative w-24 shrink-0 border-e @2xl:w-28">
            {drawn.map(({ lane, y, height }) => (
              <LaneName key={lane.name} lane={lane} place={placeOf(y, height)} player={player} />
            ))}
          </div>
          <div className="relative min-w-0 flex-1">
            <PlayerElement element={player?.timeline} />
            <HoverTip player={player} />
          </div>
        </div>
      )}
    </section>
  )
}

function SpanText({ player }: { player: Player | null }) {
  const span = usePlayerValue(player, (s) => s.span)
  return (
    <span dir="ltr" className="px-2 text-xs whitespace-nowrap text-muted-foreground tabular-nums @max-lg:hidden">
      {span && `${clock(span.t0)} – ${clock(span.t1)}`}
    </span>
  )
}

function ZoomButtons({ player }: { player: Player | null }) {
  const whole = usePlayerValue(player, (s) => s.span.whole) ?? true
  const off = usePlayerValue(player, (s) => s.status) !== "ready"
  return (
    <div role="group" aria-label="Zoom" className="flex items-center">
      <IconButton label="Zoom out" keys="−" off={off || whole} onPress={() => player?.zoomBy(0.5)}>
        <ZoomOutIcon />
      </IconButton>
      <IconButton label="Zoom in" keys="+" off={off} onPress={() => player?.zoomBy(2)}>
        <ZoomInIcon />
      </IconButton>
      <IconButton label="Fit the whole recording" keys="0" off={off || whole} onPress={() => player?.zoomTimeline(0, player.getState().durationNs)}>
        <MaximizeIcon />
      </IconButton>
    </div>
  )
}

function LaneMenu({ lanes, hidden, show }: { lanes: LaneInfo[]; hidden: string[]; show: (name: string, on: boolean) => void }) {
  const off = lanes.filter((l) => hidden.includes(l.name)).length
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger className={menuButton("ghost")} aria-label={off ? `Lanes, ${off} hidden` : "Lanes"} disabled={lanes.length === 0}>
        <ListFilterIcon />
        <span className="@max-md:sr-only">Lanes</span>
        {off > 0 && (
          <span dir="ltr" className="text-muted-foreground tabular-nums">
            {lanes.length - off}/{lanes.length}
          </span>
        )}
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-56">
        {lanes.map((l) => (
          <MenuCheckboxItem stay key={l.name} checked={!hidden.includes(l.name)} onCheckedChange={(on) => show(l.name, on)}>
            {l.color && <LaneColor color={l.color} />}
            {l.label}
            <span className="ms-auto text-xs text-muted-foreground tabular-nums">{l.count.toLocaleString("en-US")}</span>
          </MenuCheckboxItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** A lane's name. It opens the lane's row at the playhead, or its first, so that rows can be reached without a pointer: up and down go on. */
function LaneName({ lane, place, player }: { lane: LaneInfo; place: { top: number; height: number }; player: Player | null }) {
  const open = usePlayerValue(player, (s) => s.selected?.track === lane.name) ?? false
  const metrics = usePlayerValue(player, (s) => (lane.name === "perf" ? s.metrics : NONE)) ?? NONE
  // Each line's name is beside it; where they have no room, the lane's own stands for them.
  const lines = metrics.length > 0 && place.height / metrics.length >= LINE_PX
  const words = lines ? `${lane.label}: ${metrics.map((m) => metricName(m.name)).join(", ")}` : lane.label
  const look = "absolute inset-x-0 flex items-center border-t ps-3 pe-2 text-start text-xs text-muted-foreground"
  if (lane.name === "video") {
    return (
      <div style={place} className={look}>
        {lane.label}
        <VideoParts player={player} />
      </div>
    )
  }
  const read = () => player?.select({ track: lane.name as Track, row: player.rowAt(lane.name as Track, player.getState().tNs) ?? 0 })
  return (
    <button
      type="button"
      style={place}
      disabled={lane.count === 0}
      aria-label={`${words}, ${lane.count.toLocaleString("en-US")} rows: read the one at the playhead`}
      onClick={read}
      className={cn(
        look,
        "outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:ring-inset enabled:hover:bg-accent enabled:hover:text-accent-foreground",
        lines && "pe-1",
        open && "bg-accent font-medium text-accent-foreground"
      )}
    >
      {lines ? <Metrics metrics={metrics} /> : (
        <>
          {lane.color && <LaneColor color={lane.color} className="me-1.5" />}
          <span className="truncate">{lane.label}</span>
        </>
      )}
    </button>
  )
}

/** The color that a client gave its lane, as its rows have it. On a mark, not on the text, which it needn't be readable as. */
function LaneColor({ color, className }: { color: string; className?: string }) {
  return <span aria-hidden data-slot="recording-lane-color" className={cn("size-2 shrink-0 rounded-full", className)} style={{ backgroundColor: color }} />
}

/** What the canvas writes on the video's lane, for who can't see it. Not every recording says which screen a part is of. */
function VideoParts({ player }: { player: Player | null }) {
  const parts = usePlayerValue(player, (s) => s.video) ?? []
  if (parts.length < 2) return null
  return <span className="sr-only">: {parts.map((p) => `${p.display ? `${p.display} screen ` : ""}from ${clock(p.t0)}`).join(", ")}</span>
}

const METRICS = new Map([
  ["frames.fps", "fps"],
  ["frames.long", "long frames"],
  ["cpu.pct", "cpu %"],
  ["mem.footprint", "memory"],
])
const metricName = (name: string) => METRICS.get(name) ?? visible(name)
const LINE_PX = 12
const NONE: PlayerState["metrics"] = []

/** The names of the perf lane's lines from its top, each beside its own. */
function Metrics({ metrics }: { metrics: PlayerState["metrics"] }) {
  return (
    <span data-slot="recording-metrics" className="grid h-full min-w-0 flex-1 auto-rows-fr leading-none">
      {metrics.map(({ name, color }) => (
        <span key={name} className="flex min-w-0 items-center gap-1">
          {/* The color is on a mark, not on the text: a page's chart colors needn't be readable as one. */}
          <span className="h-0.5 w-2 shrink-0 rounded-full" style={{ backgroundColor: color }} />
          <span className="truncate">{metricName(name)}</span>
        </span>
      ))}
    </span>
  )
}

/** What is under the pointer. Moved by hand: a move of the mouse draws nothing in React. */
function HoverTip({ player }: { player: Player | null }) {
  const tip = React.useRef<HTMLDivElement>(null)
  React.useEffect(
    () =>
      player?.onHover((h) => {
        const el = tip.current
        const room = el?.parentElement?.clientWidth ?? 0
        if (!el) return
        el.hidden = !h?.text
        if (!h?.text) return
        el.textContent = h.text
        const left = Math.max(0, Math.min(room - el.offsetWidth, h.x - el.offsetWidth / 2))
        const above = h.y - el.offsetHeight - 4
        el.style.transform = `translate(${left}px, ${above < 0 ? h.y + h.height + 4 : above}px)`
      }),
    [player]
  )
  return (
    <div
      ref={tip}
      aria-hidden
      hidden
      data-slot="recording-hover"
      className="pointer-events-none absolute top-0 left-0 z-10 w-max max-w-full truncate rounded-md bg-foreground px-2.5 py-1 text-xs text-background tabular-nums @2xl:max-w-md"
    />
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
