"use client"

import * as React from "react"
import type { Player, Tick } from "@simee/player"
import { useTick } from "@simee/player/react"
import { PauseIcon, PlayIcon, StepBackIcon, StepForwardIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { Kbd } from "@/components/ui/kbd"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

import { RecordingKeys } from "./recording-keys"
import { NamedSlider, thumbOf } from "./recording-slider"
import { RecordingView } from "./recording-view"
import { RecordingVolume } from "./recording-volume"
import { clock, press, usePlayerValue } from "./use-recording"

const RATES = [0.25, 0.5, 1, 1.5, 2, 4]

export function Tip({ label, keys, children }: { label: string; keys?: string; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>{children}</TooltipTrigger>
      <TooltipContent>
        <span className="flex items-center gap-2">
          {label}
          {keys && <Kbd>{keys}</Kbd>}
        </span>
      </TooltipContent>
    </Tooltip>
  )
}

/** Play, step, time, speed, view and sound. */
export function RecordingTransport({ player, sound = false, className }: { player: Player | null; sound?: boolean; className?: string }) {
  const off = usePlayerValue(player, (s) => s.status) !== "ready"
  const playing = usePlayerValue(player, (s) => s.playing) ?? false
  return (
    <div
      role="group"
      aria-label="Playback"
      data-slot="recording-transport"
      className={cn("flex flex-wrap items-center gap-x-3 gap-y-2 @max-2xs:gap-x-1", className)}
    >
      <div className="flex items-center gap-1">
        <Tip label="Frame before" keys="←">
          <Button variant="ghost" size="icon-sm" aria-label="Frame before" disabled={off} onClick={() => void player?.step(-1)}>
            <StepBackIcon />
          </Button>
        </Tip>
        <Tip label={playing ? "Pause" : "Play"} keys="Space">
          <Button
            size="icon-sm"
            aria-label={playing ? "Pause" : "Play"}
            disabled={off}
            onClick={() => (playing ? player?.pause() : player?.play())}
          >
            {playing ? <PauseIcon className="fill-current" /> : <PlayIcon className="fill-current" />}
          </Button>
        </Tip>
        <Tip label="Frame after" keys="→">
          <Button variant="ghost" size="icon-sm" aria-label="Frame after" disabled={off} onClick={() => void player?.step(1)}>
            <StepForwardIcon />
          </Button>
        </Tip>
      </div>
      <TimeText player={player} />
      {/* A row of its own over the buttons where the player is narrow. */}
      <TimeSlider player={player} className="order-first basis-full @2xl:order-none @2xl:basis-0" />
      <div className="ml-auto flex items-center gap-1 @2xl:ml-0">
        {sound && <RecordingVolume player={player} />}
        <Speed player={player} disabled={off} />
        <RecordingView player={player} disabled={off} />
        <RecordingKeys className="@max-sm:hidden pointer-coarse:hidden" />
      </div>
    </div>
  )
}

function Speed({ player, disabled }: { player: Player | null; disabled: boolean }) {
  const rate = usePlayerValue(player, (s) => s.rate) ?? 1
  return (
    // Not modal: a modal menu adds a style element, which a strict Content-Security-Policy refuses.
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" className="min-w-12 px-2 tabular-nums @max-2xs:min-w-0" aria-label={`Speed, ${rate}×`} disabled={disabled}>
          {rate}×
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-24">
        <DropdownMenuRadioGroup value={String(rate)} onValueChange={(v) => player?.setRate(Number(v))}>
          {[...new Set([...RATES, rate])].sort((a, b) => a - b).map((r) => (
            <DropdownMenuRadioItem key={r} value={String(r)} className="tabular-nums">
              {r}×
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function TimeText({ player }: { player: Player | null }) {
  const duration = usePlayerValue(player, (s) => s.durationNs) ?? 0
  const text = React.useRef<HTMLSpanElement>(null)
  useTick(player, ({ time }) => {
    if (text.current) text.current.textContent = time
  })
  return (
    <div className="text-sm whitespace-nowrap tabular-nums">
      <span ref={text} data-slot="recording-time">
        {clock(0)}
      </span>
      <span className="text-muted-foreground @max-sm:hidden"> / {clock(duration)}</span>
    </div>
  )
}

/** Steps of React's own copy of the time; what the eye sees moves with every frame, by hand. */
const STEPS = 200
const KEYS: Record<string, string> = { ArrowUp: "ArrowRight", ArrowDown: "ArrowLeft" }

export function TimeSlider({ player, className }: { player: Player | null; className?: string }) {
  const off = usePlayerValue(player, (s) => s.status) !== "ready"
  const durationMs = Math.max(1, Math.round((usePlayerValue(player, (s) => s.durationNs) ?? 0) / 1e6))
  const step = usePlayerValue(player, (s) => Math.round((s.tNs / Math.max(1, s.durationNs)) * STEPS)) ?? 0
  const box = React.useRef<HTMLDivElement>(null)
  const last = React.useRef<Tick>(null)

  const paint = () => {
    const thumb = thumbOf(box.current)
    if (!last.current || !box.current || !thumb) return
    const { share, time, tNs } = last.current
    box.current.style.setProperty("--share", String(share))
    thumb.setAttribute("aria-valuetext", `${time} of ${clock(durationMs * 1e6)}`)
    thumb.setAttribute("aria-valuenow", String(Math.round(tNs / 1e6)))
  }
  useTick(player, (t) => {
    last.current = t
    paint()
  })
  // React has just written its own, coarser value.
  React.useLayoutEffect(paint)

  return (
    <div
      ref={box}
      data-slot="recording-scrubber"
      // The slider's own keys move by a thousandth of a second. These are the player's: frames, events, tenths, ends.
      onKeyDownCapture={(e) => {
        if (!/^(Arrow|Home$|End$|Page)/.test(e.key) || e.altKey || e.ctrlKey || e.metaKey) return
        e.preventDefault()
        e.stopPropagation()
        press(player, KEYS[e.key] ?? e.key, e.shiftKey)
      }}
      className={cn(
        "min-w-24 flex-1 py-1.5 [&_[data-slot=slider-range]]:right-[calc((1-var(--share,0))*(100%-1rem)+0.5rem)]! [&_[data-slot=slider]>span:last-child]:left-[calc(var(--share,0)*(100%-1rem)+0.5rem)]!",
        className
      )}
    >
      <NamedSlider
        label="Time"
        min={0}
        max={durationMs}
        step={1}
        disabled={off}
        // Never a whole millisecond, so that no place the pointer goes to is the one the slider thinks it has.
        value={[Math.min(durationMs, Math.floor((step / STEPS) * durationMs) + 0.5)]}
        onValueChange={([ms]) => void player?.seek(ms * 1e6)}
      />
    </div>
  )
}
