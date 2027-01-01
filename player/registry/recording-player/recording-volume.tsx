"use client"

import * as React from "react"
import type { Player } from "@simee/player"
import { InfoIcon, Volume2Icon, VolumeOffIcon, VolumeXIcon } from "lucide-react"

import { cn } from "@/lib/utils"

import { IconButton } from "./recording-button"
import { RecordingSlider, writeSlider } from "./recording-slider"
import { usePlayerValue } from "./use-recording"

const STEPS = new Map([["ArrowRight", 5], ["ArrowUp", 5], ["ArrowLeft", -5], ["ArrowDown", -5], ["PageUp", 20], ["PageDown", -20], ["Home", -100], ["End", 100]])

/** Whether the recording has sound. */
export const useHasSound = (player: Player | null) => (usePlayerValue(player, (s) => s.sound.status) ?? "none") !== "none"

/** The browser refuses the sound that would be heard now, until the viewer does something in the page. */
const waits = (player: Player | null) => {
  const s = player?.getState()
  return !!s && s.sound.status === "blocked" && s.playing && s.rate === 1 && !s.muted
}

/** Why the sound that the viewer expects isn't heard, in words; null when there is nothing to say. */
export function useSoundNote(player: Player | null): string | null {
  const sound = usePlayerValue(player, (s) => s.sound)
  const muted = usePlayerValue(player, (s) => s.muted)
  const waiting = usePlayerValue(player, () => waits(player))
  if (!sound || muted) return null
  if (waiting) return "The sound starts with your next click or key press"
  return sound.status === "unsupported" || sound.status === "failed" ? `No sound: ${sound.message ?? "it can’t be played"}` : null
}

/** Mute and volume; nothing for a recording without sound. */
export function RecordingVolume({ player }: { player: Player | null }) {
  const has = useHasSound(player)
  const unsupported = usePlayerValue(player, (s) => s.sound.status) === "unsupported"
  const waiting = usePlayerValue(player, () => waits(player)) ?? false
  const note = useSoundNote(player)
  const muted = usePlayerValue(player, (s) => s.muted) ?? false
  const volume = usePlayerValue(player, (s) => s.volume) ?? 1
  const silent = muted || volume === 0
  const percent = silent ? 0 : Math.round(volume * 100)
  const bar = React.useRef<HTMLDivElement>(null)
  React.useEffect(() => writeSlider(bar.current, percent / 100, { now: percent, text: `${percent}%` }), [percent, has])
  /** The press under way began while the sound waited for one: it starts the sound, and must not mute it too. */
  const starts = React.useRef(false)
  const began = () => {
    starts.current = waits(player)
  }
  if (!has) return null
  const set = (to: number) => {
    player?.setVolume(Math.min(100, Math.max(0, Math.round(to / 5) * 5)) / 100)
    player?.setMuted(false)
  }
  const step = (e: React.KeyboardEvent) => {
    const by = STEPS.get(e.key)
    if (by === undefined) return
    e.preventDefault()
    set(percent + by)
  }
  return (
    <div
      role="group"
      aria-label="Sound"
      data-slot="recording-volume"
      className="flex items-center gap-1"
      onPointerDownCapture={began}
      onKeyDownCapture={(e) => !e.repeat && began()}
      onKeyDown={(e) => {
        // On the button too: the slider isn't there where the player is narrow.
        const plain = !e.altKey && !e.ctrlKey && !e.metaKey && !e.defaultPrevented
        if (plain && !unsupported && /^Arrow(Up|Down)$/.test(e.key)) step(e)
      }}
    >
      <IconButton
        label={waiting ? "Start the sound" : "Mute"}
        note={note}
        pressed={waiting ? undefined : silent}
        off={unsupported}
        onPress={() => {
          const start = starts.current || waits(player)
          starts.current = false
          if (volume === 0) player?.setVolume(1)
          player?.setMuted(!start && !silent)
        }}
      >
        {note ? <VolumeOffIcon /> : silent ? <VolumeXIcon /> : <Volume2Icon />}
      </IconButton>
      <RecordingSlider
        bar={bar}
        label="Volume"
        className="w-16 @max-md:hidden"
        max={100}
        disabled={unsupported}
        onPick={(share) => set(share * 100)}
        onKeyDown={step}
      />
    </div>
  )
}

/**
 * The same words where they are seen, at the picture's edge, so that nothing moves when they come and go. What the viewer
 * can't help goes away by itself; the button keeps it. For the eye only: `RecordingPlayer` tells a screen reader.
 */
export function RecordingSoundNote({ player, className }: { player: Player | null; className?: string }) {
  const note = useSoundNote(player)
  const waiting = usePlayerValue(player, () => waits(player))
  const [seen, setSeen] = React.useState<string | null>(null)
  React.useEffect(() => {
    if (!note || waiting) return setSeen(null)
    const timer = setTimeout(() => setSeen(note), 8000)
    return () => clearTimeout(timer)
  }, [note, waiting])
  if (!note || note === seen) return null
  return (
    <p aria-hidden data-slot="recording-sound-note" className={cn("pointer-events-none flex gap-2 rounded-md border bg-background px-2 py-1 text-xs text-muted-foreground", className)}>
      <InfoIcon className="mt-px size-3.5 shrink-0" />
      <span className="min-w-0 [overflow-wrap:anywhere]">{note}</span>
    </p>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
