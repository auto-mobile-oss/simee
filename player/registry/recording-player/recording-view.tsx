"use client"

import * as React from "react"
import type { FlatReason, Player } from "@simee/player"
import { BoxIcon, InfoIcon, SmartphoneIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

import { usePlayerValue } from "./use-recording"

/** Asking for 3D again can only help with these. */
const PASSING: FlatReason[] = ["device-lost", "gpu-error"]

/** Flat or 3D, and what moves the camera. What can't be had is off, and the menu says why. */
export function RecordingView({ player, disabled }: { player: Player | null; disabled?: boolean }) {
  const view = usePlayerValue(player, (s) => s.view) ?? "2d"
  const flat = usePlayerValue(player, (s) => s.flat)
  const camera = usePlayerValue(player, (s) => s.camera) ?? "auto"
  const why = React.useId()
  const stay = (e: Event) => e.preventDefault()
  const solid = view === "3d"
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="sm" className="px-2" aria-label={`View, ${solid ? "3D" : "2D"}`} disabled={disabled}>
          {solid ? <BoxIcon /> : <SmartphoneIcon />}
          <span className="@max-2xs:hidden">{solid ? "3D" : "2D"}</span>
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-60" aria-describedby={flat ? why : undefined}>
        <DropdownMenuLabel>View</DropdownMenuLabel>
        <DropdownMenuRadioGroup value={view} onValueChange={(v) => void player?.setView(v === "3d" ? "3d" : "2d")}>
          <DropdownMenuRadioItem value="2d" onSelect={stay}>
            Flat video
          </DropdownMenuRadioItem>
          <DropdownMenuRadioItem value="3d" onSelect={stay} disabled={!!flat && !PASSING.includes(flat.reason)}>
            3D device
          </DropdownMenuRadioItem>
        </DropdownMenuRadioGroup>
        {flat && (
          <p id={why} className="flex gap-2 px-2 py-1.5 text-xs text-muted-foreground">
            <InfoIcon className="mt-px size-3.5 shrink-0" />
            {flat.message}
          </p>
        )}
        <DropdownMenuSeparator />
        <DropdownMenuLabel>Camera</DropdownMenuLabel>
        <DropdownMenuRadioGroup value={camera} onValueChange={(v) => player?.setCamera(v === "free" ? "free" : "auto")}>
          <DropdownMenuRadioItem value="auto" onSelect={stay} disabled={!solid}>
            Follow the device
          </DropdownMenuRadioItem>
          <DropdownMenuRadioItem value="free" onSelect={stay} disabled={!solid}>
            Move by hand
          </DropdownMenuRadioItem>
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
