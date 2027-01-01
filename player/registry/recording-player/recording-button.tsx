"use client"

import * as React from "react"

import { buttonVariants } from "@/components/ui/button"
import { Kbd } from "@/components/ui/kbd"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

type Variant = "default" | "secondary" | "ghost"

/** The look of a button for what opens a menu: the trigger is the button, so that nothing depends on `asChild` or `render`. */
export const menuButton = (variant: Variant, className?: string) => cn(buttonVariants({ variant, size: "sm" }), "h-8 px-2", className)

interface IconButtonProps {
  /** Its name, and what its tooltip says. */
  label: string
  /** The key that does the same. */
  keys?: string
  /** More about it, in the tooltip and for a screen reader. */
  note?: string | null
  /** It keeps the focus when it turns itself off, which `disabled` would lose. */
  off?: boolean
  pressed?: boolean
  onPress: () => void
  variant?: Variant
  className?: string
  children: React.ReactNode
}

export function IconButton({ label, keys, note, off = false, pressed, onPress, variant = "ghost", className, children }: IconButtonProps) {
  return (
    <Tooltip>
      <TooltipTrigger
        type="button"
        aria-label={label}
        aria-description={note ?? undefined}
        aria-pressed={pressed}
        aria-disabled={off || undefined}
        onClick={() => !off && onPress()}
        className={cn(buttonVariants({ variant, size: "icon" }), "size-8 aria-disabled:opacity-50", className)}
      >
        {children}
      </TooltipTrigger>
      <TooltipContent>
        <span className="flex items-center gap-2">
          {label}
          {keys && <Kbd>{keys}</Kbd>}
        </span>
        {note && <span className="block max-w-56">{note}</span>}
      </TooltipContent>
    </Tooltip>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
