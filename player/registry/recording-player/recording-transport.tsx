"use client"

import * as React from "react"
import type { Player, Tick } from "@simee/player"
import { useTick } from "@simee/player/react"
import { InfoIcon, PauseIcon, PlayIcon, RepeatIcon, StepBackIcon, StepForwardIcon } from "lucide-react"

import { DropdownMenu, DropdownMenuContent, DropdownMenuRadioGroup, DropdownMenuTrigger } from "@/components/ui/dropdown-menu"
import { cn } from "@/lib/utils"

import { IconButton, menuButton } from "./recording-button"
import { RecordingKeys } from "./recording-keys"
import { RecordingSlider, writeSlider } from "./recording-slider"
import { MenuRadioItem } from "./recording-ui"
import { RecordingView } from "./recording-view"
import { RecordingVolume, useHasSound } from "./recording-volume"
import { clock, press, usePlayerValue } from "./use-recording"

const RATES = [0.25, 0.5, 1, 1.5, 2, 4]

/** Play, step, time, speed, view and sound. */
export function RecordingTransport({ player, className }: { player: Player | null; className?: string }) {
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
        <IconButton label="Frame before" keys="←" off={off} onPress={() => void player?.step(-1)}>
          <StepBackIcon />
        </IconButton>
        <IconButton
          label={playing ? "Pause" : "Play"}
          keys="Space"
          variant="default"
          off={off}
          onPress={() => (playing ? player?.pause() : player?.play())}
        >
          {playing ? <PauseIcon className="fill-current" /> : <PlayIcon className="fill-current" />}
        </IconButton>
        <IconButton label="Frame after" keys="→" off={off} onPress={() => void player?.step(1)}>
          <StepForwardIcon />
        </IconButton>
      </div>
      <TimeText player={player} />
      {/* A row of its own over the buttons where the player is narrow. */}
      <TimeSlider player={player} className="order-first basis-full @2xl:order-none @2xl:basis-0" />
      <div className="ms-auto flex items-center gap-1 @2xl:ms-0">
        <RecordingVolume player={player} />
        <Speed player={player} disabled={off} />
        <Loop player={player} disabled={off} />
        <RecordingView player={player} disabled={off} />
        <RecordingKeys player={player} className="@max-sm:hidden pointer-coarse:hidden" />
      </div>
    </div>
  )
}

function Speed({ player, disabled }: { player: Player | null; disabled: boolean }) {
  const rate = usePlayerValue(player, (s) => s.rate) ?? 1
  const sound = useHasSound(player)
  const id = React.useId()
  return (
    // Not modal: a modal menu adds a style element, which a strict Content-Security-Policy refuses.
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger
        className={menuButton("ghost", "min-w-12 tabular-nums @max-2xs:min-w-0")}
        aria-label={`Speed, ${rate}×`}
        disabled={disabled}
      >
        {rate}×
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className={cn("min-w-0", sound ? "w-40" : "w-24")} aria-describedby={sound ? `${id}sound` : undefined}>
        <DropdownMenuRadioGroup value={String(rate)} onValueChange={(v: string) => player?.setRate(Number(v))}>
          {[...new Set([...RATES, rate])].sort((a, b) => a - b).map((r) => (
            <MenuRadioItem key={r} value={String(r)} className="tabular-nums">
              {r}×
            </MenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        {sound && (
          <p id={`${id}sound`} className="flex gap-2 px-2 py-1.5 text-xs text-muted-foreground">
            <InfoIcon className="mt-px size-3.5 shrink-0" />
            There is sound at 1× only
          </p>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Over and over: the range, or without one the whole recording. Where there is no room for it, the range's menu has it too. */
function Loop({ player, disabled }: { player: Player | null; disabled: boolean }) {
  const loop = usePlayerValue(player, (s) => s.range?.loop) ?? false
  return (
    <IconButton
      label="Loop"
      keys="L"
      variant={loop ? "secondary" : "ghost"}
      pressed={loop}
      off={disabled}
      onPress={() => player?.setLoop(!loop)}
      className="@max-sm:hidden"
    >
      <RepeatIcon />
    </IconButton>
  )
}

function TimeText({ player }: { player: Player | null }) {
  const duration = usePlayerValue(player, (s) => s.durationNs) ?? 0
  const text = React.useRef<HTMLSpanElement>(null)
  const write = (time: string) => {
    if (text.current) text.current.textContent = time
  }
  // Another recording begins at its start.
  React.useEffect(() => write(clock(0)), [player])
  useTick(player, ({ time }) => write(time))
  return (
    <div dir="ltr" className="text-sm whitespace-nowrap tabular-nums">
      <span ref={text} data-slot="recording-time">
        {clock(0)}
      </span>
      <span className="text-muted-foreground @max-sm:hidden"> / {clock(duration)}</span>
    </div>
  )
}

/** The slider's keys are the player's: frames, events, tenths of the recording, its ends. */
const KEYS = new Map([
  ["ArrowRight", "ArrowRight"],
  ["ArrowUp", "ArrowRight"],
  ["ArrowLeft", "ArrowLeft"],
  ["ArrowDown", "ArrowLeft"],
  ["Home", "Home"],
  ["End", "End"],
  ["PageUp", "PageUp"],
  ["PageDown", "PageDown"],
])

export function TimeSlider({ player, className }: { player: Player | null; className?: string }) {
  const off = usePlayerValue(player, (s) => s.status) !== "ready"
  const playing = usePlayerValue(player, (s) => s.playing) ?? false
  const duration = usePlayerValue(player, (s) => s.durationNs) ?? 0
  const bar = React.useRef<HTMLDivElement>(null)
  const last = React.useRef<Tick | null>(null)
  /** The time that a screen reader was given: while playing, a new one once a second. */
  const told = React.useRef(0)

  const tell = () => {
    const tNs = last.current?.tNs ?? 0
    told.current = tNs
    writeSlider(bar.current, last.current?.share ?? 0, { now: Math.round(tNs / 1e6), text: `${last.current?.time ?? clock(0)} of ${clock(duration)}` })
  }
  React.useEffect(() => {
    last.current = null
  }, [player])
  React.useEffect(tell, [player, playing, duration])
  useTick(player, (t) => {
    last.current = t
    if (!playing || t.tNs < told.current || t.tNs >= told.current + 1e9) tell()
    else writeSlider(bar.current, t.share)
  })

  return (
    <div data-slot="recording-scrubber" className={cn("min-w-24 flex-1", className)}>
      <RecordingSlider
        bar={bar}
        label="Time"
        max={Math.max(1, Math.round(duration / 1e6))}
        disabled={off}
        onPick={(share) => void player?.seek(share * duration)}
        onKeyDown={(e) => {
          const key = KEYS.get(e.key)
          if (!key) return
          e.preventDefault()
          press(player, key, e.shiftKey)
        }}
      />
    </div>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
