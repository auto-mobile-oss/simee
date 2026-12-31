"use client"

import * as React from "react"
import type { LaneInfo, Player, Track } from "@simee/player"
import { ListFilterIcon, MaximizeIcon, ZoomInIcon, ZoomOutIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Skeleton } from "@/components/ui/skeleton"
import { cn } from "@/lib/utils"

import { RecordingRange } from "./recording-range"
import { Tip } from "./recording-transport"
import { clock, PlayerElement, usePlayerValue } from "./use-recording"

/** Shows `factor` times as much, about the playhead, or about the middle when that is off the screen. */
function zoom(player: Player, factor: number) {
  const { span, tNs, durationNs } = player.getState()
  const width = Math.min(durationNs, (span.t1 - span.t0) * factor)
  const about = tNs >= span.t0 && tNs <= span.t1 ? tNs : (span.t0 + span.t1) / 2
  const start = about - ((about - span.t0) / (span.t1 - span.t0)) * width
  const t0 = Math.max(0, Math.min(durationNs - width, start))
  player.zoomTimeline(t0, t0 + width)
}

/** Every track over time, with the names of its lanes and its toolbar. */
export function RecordingTimeline({ player, className }: { player: Player | null; className?: string }) {
  const status = usePlayerValue(player, (s) => s.status) ?? "loading"
  const lanes = usePlayerValue(player, (s) => s.lanes) ?? []
  const [hidden, setHidden] = React.useState<string[]>([])
  // The video's lane is only a band until the player lists it with the others, and says what is in it.
  const bare = !lanes.some((l) => l.name === "video")
  // What was hidden stays hidden in the next recording.
  React.useEffect(() => player?.hideLanes(bare ? ["video", ...hidden] : hidden), [player, hidden, bare])
  const show = (name: string, on: boolean) => setHidden((all) => [...all.filter((n) => n !== name), ...(on ? [] : [name])])

  const drawn = lanes.flatMap((l) => (l.place ? [{ lane: l, ...l.place }] : []))
  // The lines between the lanes are in the middle of the gaps between them.
  const gap = drawn.length > 1 ? drawn[1].y - drawn[0].y - drawn[0].height : 0
  return (
    <section aria-label="Timeline" data-slot="recording-timeline" className={cn("overflow-hidden rounded-lg border", className)}>
      <div className="flex flex-wrap items-center gap-x-1 border-b py-1 pr-1 pl-3">
        <h3 className="text-sm font-medium">Timeline</h3>
        <SpanText player={player} />
        <div className="ml-auto flex items-center gap-1">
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
          <div className="relative w-24 shrink-0 border-r @2xl:w-28">
            {drawn.map(({ lane, y, height }) => (
              <LaneName key={lane.name} lane={lane} place={{ top: y - gap / 2, height: height + gap }} player={player} />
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
    <span className="px-2 text-xs whitespace-nowrap text-muted-foreground tabular-nums @max-lg:hidden">
      {span && `${clock(span.t0)} – ${clock(span.t1)}`}
    </span>
  )
}

function ZoomButtons({ player }: { player: Player | null }) {
  const whole = usePlayerValue(player, (s) => s.span.whole) ?? true
  const off = usePlayerValue(player, (s) => s.status) !== "ready"
  return (
    <div role="group" aria-label="Zoom" className="flex items-center">
      <Tip label="Zoom out" keys="−">
        <Button variant="ghost" size="icon-sm" aria-label="Zoom out" disabled={off || whole} onClick={() => player && zoom(player, 2)}>
          <ZoomOutIcon />
        </Button>
      </Tip>
      <Tip label="Zoom in" keys="+">
        <Button variant="ghost" size="icon-sm" aria-label="Zoom in" disabled={off} onClick={() => player && zoom(player, 0.5)}>
          <ZoomInIcon />
        </Button>
      </Tip>
      <Tip label="Fit the whole recording" keys="0">
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Fit the whole recording"
          disabled={off || whole}
          onClick={() => player?.zoomTimeline(0, player.getState().durationNs)}
        >
          <MaximizeIcon />
        </Button>
      </Tip>
    </div>
  )
}

function LaneMenu({ lanes, hidden, show }: { lanes: LaneInfo[]; hidden: string[]; show: (name: string, on: boolean) => void }) {
  const off = lanes.filter((l) => hidden.includes(l.name)).length
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" className="px-2" aria-label={off ? `Lanes, ${off} hidden` : "Lanes"} disabled={lanes.length === 0}>
          <ListFilterIcon />
          <span className="@max-md:sr-only">Lanes</span>
          {off > 0 && <span className="text-muted-foreground tabular-nums">{lanes.length - off}/{lanes.length}</span>}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-52">
        {lanes.map((l) => (
          <DropdownMenuCheckboxItem
            key={l.name}
            checked={!hidden.includes(l.name)}
            onSelect={(e) => e.preventDefault()}
            onCheckedChange={(on) => show(l.name, on)}
          >
            {l.label}
            <span className="ml-auto text-xs text-muted-foreground tabular-nums">{l.count.toLocaleString("en-US")}</span>
          </DropdownMenuCheckboxItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** A lane's name. It opens the lane's first row, so that every row can be reached without a pointer: up and down go on. */
function LaneName({ lane, place, player }: { lane: LaneInfo; place: { top: number; height: number }; player: Player | null }) {
  const open = usePlayerValue(player, (s) => s.selected?.track === lane.name) ?? false
  const look = "absolute inset-x-0 flex items-center border-t pr-2 pl-3 text-left text-xs text-muted-foreground"
  if (lane.name === "video") {
    return (
      <div style={place} className={look}>
        {lane.label}
      </div>
    )
  }
  return (
    <button
      type="button"
      style={place}
      disabled={lane.count === 0}
      aria-label={`${lane.label}, ${lane.count.toLocaleString("en-US")} rows: read the first`}
      onClick={() => player?.select({ track: lane.name as Track, row: 0 })}
      className={cn(
        look,
        "outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:ring-inset enabled:hover:bg-accent enabled:hover:text-accent-foreground",
        open && "bg-accent font-medium text-accent-foreground"
      )}
    >
      <span className="truncate">{lane.label}</span>
    </button>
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
