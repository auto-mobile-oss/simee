"use client"

import * as React from "react"
import type { Player, PlayerOptions } from "@simee/player"
import { usePlayer } from "@simee/player/react"
import { TriangleAlertIcon } from "lucide-react"

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { TooltipProvider } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

import { RecordingDetails } from "./recording-details"
import { RecordingStage } from "./recording-stage"
import { RecordingTimeline } from "./recording-timeline"
import { RecordingTransport } from "./recording-transport"
import { useSoundNote } from "./recording-volume"
import { usePlayerValue } from "./use-recording"

export interface RecordingPlayerProps extends PlayerOptions {
  className?: string
  /** Gets the player once it is there, and null when it goes. */
  onPlayer?: (player: Player | null) => void
}

/** A recording: its picture, its controls, its timeline and the selected row. As wide as its place; its height is its own. */
export function RecordingPlayer(props: RecordingPlayerProps) {
  const [attempt, setAttempt] = React.useState(0)
  return <Attempt key={attempt} {...props} again={attempt > 0} onRetry={() => setAttempt((n) => n + 1)} />
}

function Attempt({ className, onPlayer, again, onRetry, ...options }: RecordingPlayerProps & { again: boolean; onRetry: () => void }) {
  const player = usePlayer(options)
  const title = usePlayerValue(player, (s) => s.title)
  const failed = usePlayerValue(player, (s) => s.status) === "failed"
  const root = React.useRef<HTMLDivElement>(null)
  useKeys(root, player)
  // The button that asked for another try is gone, and the focus was on it.
  React.useEffect(() => {
    if (again) root.current?.focus({ preventScroll: true })
  }, [again])

  const tell = React.useRef(onPlayer)
  React.useEffect(() => {
    tell.current = onPlayer
  })
  React.useEffect(() => {
    if (!player) return
    tell.current?.(player)
    return () => tell.current?.(null)
  }, [player])

  return (
    <TooltipProvider>
      <div
        ref={root}
        // A click between the controls leaves the arrows and the letters with the player.
        tabIndex={-1}
        role="region"
        aria-label={title ? `Recording: ${title}` : "Recording"}
        data-slot="recording-player"
        className={cn("@container w-full min-w-0 outline-none", className)}
      >
        <div className="grid gap-3 @3xl:grid-cols-[minmax(0,1fr)_18rem]">
          <RecordingStage player={player} onRetry={onRetry} className={cn("h-80 @lg:h-96 @3xl:h-110", failed && "@3xl:col-span-2")} />
          {!failed && (
            <>
              <div className="flex min-w-0 flex-col gap-3 @3xl:col-span-2">
                <PartlyFailed player={player} />
                <RecordingTransport player={player} />
                <RecordingTimeline player={player} />
              </div>
              <RecordingDetails player={player} className="max-h-110 @3xl:col-start-2 @3xl:row-start-1 @3xl:h-110" />
            </>
          )}
        </div>
        <Said player={player} />
      </div>
    </TooltipProvider>
  )
}

/**
 * Gives the player the keys pressed in it. On the element itself, not through React: the keys of an open menu, which is
 * elsewhere in the page, would reach a React handler here.
 */
function useKeys(root: React.RefObject<HTMLElement | null>, player: Player | null) {
  React.useEffect(() => {
    const el = root.current
    if (!el || !player) return
    const down = (e: KeyboardEvent) => {
      const at = e.target instanceof Element ? e.target : null
      // These scroll the page: they are the player's only where the picture or the timeline itself has the focus. The time's
      // slider has the others for itself, and no use for Space.
      const own = player.stage.contains(at) || player.timeline.contains(at) || (e.key === " " && at?.closest("[data-slot=recording-scrubber]"))
      if (/^(Home|End|Page(Up|Down)| )$/.test(e.key) && !own) return
      if (/^Arrow(Up|Down)$/.test(e.key)) {
        // They open a menu from its button, scroll a long row, and change the volume.
        const scrolls = at?.closest("[data-scrolls]")
        if (at?.closest("[aria-haspopup=menu], [data-slot=recording-volume]") || (scrolls && scrolls.scrollHeight > scrolls.clientHeight)) return
      }
      // The row that it closes is where the focus is.
      if (e.key === "Escape" && at?.closest("[data-slot=recording-details]")) player.stage.focus({ preventScroll: true })
      player.key(e)
    }
    el.addEventListener("keydown", down)
    return () => el.removeEventListener("keydown", down)
  }, [root, player])
}

/** The recording plays, but its video or one of its tracks can't be read. */
function PartlyFailed({ player }: { player: Player | null }) {
  const status = usePlayerValue(player, (s) => s.status)
  const error = usePlayerValue(player, (s) => s.error)
  if (status !== "ready" || !error) return null
  return (
    <Alert variant="destructive">
      <TriangleAlertIcon />
      <AlertTitle>A part of the recording can’t be shown</AlertTitle>
      <AlertDescription className="[overflow-wrap:anywhere]">{error.message}</AlertDescription>
    </Alert>
  )
}

/** What a screen reader hears of what the picture shows. The running time isn't part of it. */
function Said({ player }: { player: Player | null }) {
  const status = usePlayerValue(player, (s) => s.status)
  const buffering = usePlayerValue(player, (s) => s.buffering)
  const flat = usePlayerValue(player, (s) => s.flat?.message)
  const sound = useSoundNote(player)
  return (
    <>
      <p role="status" className="sr-only">
        {status === "loading" ? "Loading the recording" : buffering ? "Waiting for the video" : ""}
      </p>
      {/* Places of their own: beside other words they would be read again whenever those change. */}
      <p role="status" className="sr-only">
        {flat && `Flat view. ${flat}`}
      </p>
      <p role="status" className="sr-only">
        {sound}
      </p>
    </>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
