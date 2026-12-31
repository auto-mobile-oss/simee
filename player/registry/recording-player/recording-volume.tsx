"use client"

import type { Player } from "@simee/player"
import { Volume2Icon, VolumeXIcon } from "lucide-react"

import { Button } from "@/components/ui/button"

import { NamedSlider } from "./recording-slider"
import { usePlayerValue } from "./use-recording"

/** Mute and volume. Show it only for a recording that has sound. */
export function RecordingVolume({ player }: { player: Player | null }) {
  const muted = usePlayerValue(player, (s) => s.muted) ?? false
  const volume = usePlayerValue(player, (s) => s.volume) ?? 1
  const silent = muted || volume === 0
  return (
    <div role="group" aria-label="Sound" data-slot="recording-volume" className="flex items-center gap-1">
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Mute"
        aria-pressed={silent}
        disabled={!player}
        onClick={() => {
          if (volume === 0) player?.setVolume(1)
          player?.setMuted(!silent)
        }}
      >
        {silent ? <VolumeXIcon /> : <Volume2Icon />}
      </Button>
      <NamedSlider
        label="Volume"
        className="w-16 @max-md:hidden"
        max={100}
        step={5}
        value={[silent ? 0 : Math.round(volume * 100)]}
        disabled={!player}
        onValueChange={([v]) => {
          player?.setVolume(v / 100)
          player?.setMuted(false)
        }}
      />
    </div>
  )
}
