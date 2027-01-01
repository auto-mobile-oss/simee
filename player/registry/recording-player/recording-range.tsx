"use client"

import type { Player } from "@simee/player"
import { ScanLineIcon } from "lucide-react"

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

import { menuButton } from "./recording-button"
import { MenuCheckboxItem, MenuItem } from "./recording-ui"
import { clock, press, usePlayerValue } from "./use-recording"

/** The part of the recording that is selected: a drag with Shift over the timeline makes one too. */
export function RecordingRange({ player }: { player: Player | null }) {
  const range = usePlayerValue(player, (s) => s.range)
  const duration = usePlayerValue(player, (s) => s.durationNs) ?? 0
  // A loop without a range has made the whole recording one.
  const part = range && (range.t0 > 0 || range.t1 < duration)
  const words = part ? `${clock(range.t0)} – ${clock(range.t1)}` : null
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger className={menuButton(part ? "secondary" : "ghost", "tabular-nums")} aria-label={words ? `Range, ${words}` : "Range"}>
        <ScanLineIcon className="rotate-90" />
        {words ? <span dir="ltr">{words}</span> : <span className="@max-md:sr-only">Range</span>}
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-52">
        <MenuItem onChoose={() => press(player, "i")}>
          Start at the playhead<DropdownMenuShortcut>I</DropdownMenuShortcut>
        </MenuItem>
        <MenuItem onChoose={() => press(player, "o")}>
          End at the playhead<DropdownMenuShortcut>O</DropdownMenuShortcut>
        </MenuItem>
        <MenuItem disabled={!part} onChoose={() => range && player?.zoomTimeline(range.t0, range.t1)}>
          Zoom to it
        </MenuItem>
        <MenuItem disabled={!range} onChoose={() => player?.selectRange(null)}>
          Clear
        </MenuItem>
        <DropdownMenuSeparator />
        <MenuCheckboxItem checked={range?.loop ?? false} onCheckedChange={(on) => player?.setLoop(on)}>
          Loop<DropdownMenuShortcut>L</DropdownMenuShortcut>
        </MenuCheckboxItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
