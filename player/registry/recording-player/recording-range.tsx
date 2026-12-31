"use client"

import type { Player } from "@simee/player"
import { ScanLineIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

import { clock, press, usePlayerValue } from "./use-recording"

/** The part of the recording that is selected: a drag with Shift over the timeline makes one too. */
export function RecordingRange({ player }: { player: Player | null }) {
  const range = usePlayerValue(player, (s) => s.range)
  const words = range && `${clock(range.t0)} – ${clock(range.t1)}`
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant={range ? "secondary" : "ghost"} size="sm" className="px-2 tabular-nums" aria-label={words ? `Range, ${words}` : "Range"}>
          <ScanLineIcon className="rotate-90" />
          {words ?? <span className="@max-md:sr-only">Range</span>}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-52">
        <DropdownMenuItem onSelect={() => press(player, "i")}>
          Start at the playhead<DropdownMenuShortcut>I</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => press(player, "o")}>
          End at the playhead<DropdownMenuShortcut>O</DropdownMenuShortcut>
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuCheckboxItem checked={range?.loop ?? false} disabled={!range} onCheckedChange={() => press(player, "l")}>
          Loop<DropdownMenuShortcut>L</DropdownMenuShortcut>
        </DropdownMenuCheckboxItem>
        <DropdownMenuItem inset disabled={!range} onSelect={() => range && player?.zoomTimeline(range.t0, range.t1)}>
          Zoom to it
        </DropdownMenuItem>
        <DropdownMenuItem inset disabled={!range} onSelect={() => player?.selectRange(null)}>
          Clear
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
