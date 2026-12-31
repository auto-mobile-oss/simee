"use client"

import * as React from "react"

import { Slider } from "@/components/ui/slider"

/** The thumb of a shadcn slider, which is what has the slider's role. */
export const thumbOf = (box: HTMLElement | null) => box?.querySelector<HTMLElement>("[role=slider]")

/** shadcn's slider with a name: it passes none on to its thumb. */
export function NamedSlider({ label, ...props }: React.ComponentProps<typeof Slider> & { label: string }) {
  const box = React.useRef<HTMLDivElement>(null)
  React.useLayoutEffect(() => thumbOf(box.current)?.setAttribute("aria-label", label))
  return (
    <div ref={box} className="contents">
      <Slider {...props} />
    </div>
  )
}
