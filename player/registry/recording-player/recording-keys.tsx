"use client"

import * as React from "react"
import { KeyboardIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { Kbd } from "@/components/ui/kbd"
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover"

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
export function RecordingKeys({ className }: { className?: string }) {
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button variant="ghost" size="icon-sm" aria-label="Keyboard shortcuts" className={className}>
          <KeyboardIcon />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" aria-label="Keyboard shortcuts" className="w-80">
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
      </PopoverContent>
    </Popover>
  )
}
