"use client"

// What differs between shadcn's styles on Base UI and on Radix is in this file, and in no other of the player's. This one
// is for Base UI, which `shadcn init` installs unless told otherwise.
import * as React from "react"

import { DropdownMenuCheckboxItem, DropdownMenuItem, DropdownMenuRadioItem } from "@/components/ui/dropdown-menu"

interface ItemProps {
  disabled?: boolean
  className?: string
  children: React.ReactNode
}

/** `stay`: the menu stays open after a choice. */
interface ChoiceProps extends ItemProps {
  stay?: boolean
}

export function MenuItem({ onChoose, ...props }: ItemProps & { onChoose: () => void }) {
  return <DropdownMenuItem onClick={onChoose} {...props} />
}

export function MenuCheckboxItem({ stay = false, ...props }: ChoiceProps & { checked: boolean; onCheckedChange: (on: boolean) => void }) {
  return <DropdownMenuCheckboxItem closeOnClick={!stay} {...props} />
}

export function MenuRadioItem({ stay = false, ...props }: ChoiceProps & { value: string }) {
  return <DropdownMenuRadioItem closeOnClick={!stay} {...props} />
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
