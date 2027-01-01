"use client"

import * as React from "react"
import type { FlatReason, Player } from "@simee/player"
import { BoxIcon, InfoIcon, SmartphoneIcon } from "lucide-react"

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"

import { menuButton } from "./recording-button"
import { MenuRadioItem } from "./recording-ui"
import { usePlayerValue } from "./use-recording"

/** Asking for 3D again can only help with these. */
const PASSING: FlatReason[] = ["software", "device-lost", "gpu-error"]

/** Flat or 3D, and what moves the camera. What can't be had is off, and the menu says why. */
export function RecordingView({ player, disabled }: { player: Player | null; disabled?: boolean }) {
  const view = usePlayerValue(player, (s) => s.view) ?? "2d"
  const flat = usePlayerValue(player, (s) => s.flat)
  const camera = usePlayerValue(player, (s) => s.camera) ?? "auto"
  const id = React.useId()
  const solid = view === "3d"
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger className={menuButton("ghost")} aria-label={`View, ${solid ? "3D" : "2D"}`} disabled={disabled}>
        {solid ? <BoxIcon /> : <SmartphoneIcon />}
        <span className="@max-2xs:hidden">{solid ? "3D" : "2D"}</span>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-60" aria-describedby={flat ? `${id}why` : undefined}>
        <DropdownMenuGroup aria-labelledby={`${id}view`}>
          <DropdownMenuLabel id={`${id}view`}>View</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={view} onValueChange={(v: string) => void player?.setView(v === "3d" ? "3d" : "2d")}>
            <MenuRadioItem stay value="2d">
              Flat video
            </MenuRadioItem>
            <MenuRadioItem stay value="3d" disabled={!!flat && !PASSING.includes(flat.reason)}>
              3D device
            </MenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
        {flat && (
          <p id={`${id}why`} className="flex gap-2 px-2 py-1.5 text-xs text-muted-foreground">
            <InfoIcon className="mt-px size-3.5 shrink-0" />
            {flat.message}
          </p>
        )}
        <DropdownMenuSeparator />
        <DropdownMenuGroup aria-labelledby={`${id}camera`}>
          <DropdownMenuLabel id={`${id}camera`}>Camera</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={camera} onValueChange={(v: string) => player?.setCamera(v === "free" ? "free" : "auto")}>
            <MenuRadioItem stay value="auto" disabled={!solid}>
              Follow the device
            </MenuRadioItem>
            <MenuRadioItem stay value="free" disabled={!solid}>
              Move by hand
            </MenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
