"use client"

import * as React from "react"
import type { Player } from "@simee/player"
import { Volume2Icon, VolumeXIcon } from "lucide-react"

import { IconButton } from "./recording-button"
import { RecordingSlider, writeSlider } from "./recording-slider"
import { usePlayerValue } from "./use-recording"

const STEPS = new Map([["ArrowRight", 5], ["ArrowUp", 5], ["ArrowLeft", -5], ["ArrowDown", -5], ["PageUp", 20], ["PageDown", -20], ["Home", -100], ["End", 100]])

/** Mute and volume. Show it only for a recording that has sound. */
export function RecordingVolume({ player }: { player: Player | null }) {
  const muted = usePlayerValue(player, (s) => s.muted) ?? false
  const volume = usePlayerValue(player, (s) => s.volume) ?? 1
  const silent = muted || volume === 0
  const percent = silent ? 0 : Math.round(volume * 100)
  const bar = React.useRef<HTMLDivElement>(null)
  React.useEffect(() => writeSlider(bar.current, percent / 100, { now: percent, text: `${percent}%` }), [percent])
  const set = (to: number) => {
    player?.setVolume(Math.min(100, Math.max(0, Math.round(to / 5) * 5)) / 100)
    player?.setMuted(false)
  }
  return (
    <div role="group" aria-label="Sound" data-slot="recording-volume" className="flex items-center gap-1">
      <IconButton
        label="Mute"
        pressed={silent}
        off={!player}
        onPress={() => {
          if (volume === 0) player?.setVolume(1)
          player?.setMuted(!silent)
        }}
      >
        {silent ? <VolumeXIcon /> : <Volume2Icon />}
      </IconButton>
      <RecordingSlider
        bar={bar}
        label="Volume"
        className="w-16 @max-md:hidden"
        max={100}
        disabled={!player}
        onPick={(share) => set(share * 100)}
        onKeyDown={(e) => {
          const by = STEPS.get(e.key)
          if (by === undefined) return
          e.preventDefault()
          set(percent + by)
        }}
      />
    </div>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
