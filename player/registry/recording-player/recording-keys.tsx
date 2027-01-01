"use client"

import * as React from "react"
import type { Player } from "@simee/player"
import { KeyboardIcon } from "lucide-react"

import { buttonVariants } from "@/components/ui/button"
import { Kbd } from "@/components/ui/kbd"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"
import { cn } from "@/lib/utils"

import { useHasSound } from "./recording-volume"

const KEYS: [keys: string[], what: string][] = [
  [["Space"], "Play or pause"],
  [["←", "→"], "Frame before, after"],
  [["⇧ ←", "⇧ →"], "Event before, after"],
  [["⇧ M", "M"], "Marker before, after"],
  [["Home", "End"], "Start, end"],
  [["Page Down", "Page Up"], "A tenth back, on"],
  [["[", "]"], "Slower, faster"],
  [["I", "O"], "Range start, end"],
  [["L"], "Loop"],
  [["↑", "↓"], "Row before, after"],
  [["−", "+", "0"], "Zoom the timeline, fit it"],
  [["V"], "Flat or 3D"],
  [["Esc"], "Close the row or range"],
]

/** The keys the player takes while the focus is in it. */
export function RecordingKeys({ player, className }: { player: Player | null; className?: string }) {
  const sound = useHasSound(player)
  return (
    <Popover>
      <PopoverTrigger aria-label="Keyboard shortcuts" className={cn(buttonVariants({ variant: "ghost", size: "icon" }), "size-8", className)}>
        <KeyboardIcon />
      </PopoverTrigger>
      <PopoverContent align="end" aria-label="Keyboard shortcuts" className="w-80 p-4">
        <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-1.5 text-xs">
          {KEYS.map(([keys, what]) => (
            <React.Fragment key={what}>
              <dt className="flex gap-1">
                {keys.map((k) => (
                  <Kbd key={k}>{k}</Kbd>
                ))}
              </dt>
              <dd className="text-right text-muted-foreground">{what}</dd>
            </React.Fragment>
          ))}
        </dl>
        <p className="mt-3 text-xs text-muted-foreground">Space, Home, End and the Page keys are for when the picture, the time’s slider or the timeline has the focus.{sound && " On the sound’s button, ↑ and ↓ change the volume, and Space or Enter mutes."}</p>
      </PopoverContent>
    </Popover>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
