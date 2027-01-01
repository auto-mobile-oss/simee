"use client"

import * as React from "react"

import { cn } from "@/lib/utils"

interface RecordingSliderProps {
  label: string
  max: number
  disabled?: boolean
  /** Where the pointer is, 0 to 1. */
  onPick: (share: number) => void
  onKeyDown: (e: React.KeyboardEvent) => void
  /** For who writes the value by hand, with `writeSlider`. */
  bar: React.ComponentProps<"div">["ref"]
  className?: string
}

/** Moves the thumb. What a screen reader reads changes only with `value`, so that it isn't read out in every frame. */
export function writeSlider(bar: HTMLElement | null, share: number, value?: { now: number; text: string }) {
  if (!bar) return
  bar.style.setProperty("--share", String(share))
  if (!value) return
  bar.setAttribute("aria-valuenow", String(value.now))
  bar.setAttribute("aria-valuetext", value.text)
}

/**
 * A slider in the look of shadcn's. It isn't shadcn's own because that one draws React for each value, names no thumb,
 * and is another element on Base UI than on Radix.
 */
export function RecordingSlider({ label, max, disabled = false, onPick, onKeyDown, bar, className }: RecordingSliderProps) {
  const pick = (e: React.PointerEvent<HTMLDivElement>) => {
    const { left, width } = e.currentTarget.getBoundingClientRect()
    // The thumb is a rem wide, and its middle is what the pointer is at.
    const half = parseFloat(getComputedStyle(document.documentElement).fontSize) / 2
    onPick(Math.min(1, Math.max(0, (e.clientX - left - half) / Math.max(1, width - 2 * half))))
  }
  return (
    <div
      ref={bar}
      role="slider"
      tabIndex={disabled ? -1 : 0}
      aria-label={label}
      aria-disabled={disabled || undefined}
      aria-valuemin={0}
      aria-valuemax={max}
      aria-valuenow={0}
      // Time goes from left to right, in the timeline too, whichever way the page is read.
      dir="ltr"
      data-slot="recording-slider"
      onPointerDown={(e) => {
        if (disabled || e.button !== 0) return
        e.currentTarget.setPointerCapture(e.pointerId)
        pick(e)
      }}
      onPointerMove={(e) => {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) pick(e)
      }}
      onKeyDown={(e) => {
        if (!disabled && !e.altKey && !e.ctrlKey && !e.metaKey) onKeyDown(e)
      }}
      className={cn("group/slider relative flex h-6 touch-none items-center outline-none select-none aria-disabled:opacity-50", className)}
    >
      <span data-slot="recording-slider-track" className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
        <span className="block h-full w-[calc(var(--share,0)*(100%-1rem)+0.5rem)] bg-primary" />
      </span>
      <span
        data-slot="recording-slider-thumb"
        className="absolute left-[calc(var(--share,0)*(100%-1rem))] size-4 rounded-full border border-primary bg-background shadow-sm ring-ring/50 transition-shadow group-hover/slider:ring-4 group-focus-visible/slider:ring-4 group-aria-disabled/slider:ring-0"
      />
    </div>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
