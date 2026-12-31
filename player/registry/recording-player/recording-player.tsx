"use client"

import * as React from "react"
import type { Player, PlayerOptions, PlayerState } from "@simee/player"
import { usePlayer } from "@simee/player/react"
import { TriangleAlertIcon } from "lucide-react"

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { TooltipProvider } from "@/components/ui/tooltip"
import { cn } from "@/lib/utils"

import { RecordingDetails } from "./recording-details"
import { RecordingStage } from "./recording-stage"
import { RecordingTimeline } from "./recording-timeline"
import { RecordingTransport } from "./recording-transport"
import { usePlayerValue } from "./use-recording"

export interface RecordingPlayerProps extends PlayerOptions {
  className?: string
  /** Shows the mute button and the volume. Leave it out for a recording without sound. */
  sound?: boolean
  /** Gets the player once it is there, and null when it goes. */
  onPlayer?: (player: Player | null) => void
}

/** A recording: its picture, its controls, its timeline and the selected row. As wide as its place; its height is its own. */
export function RecordingPlayer(props: RecordingPlayerProps) {
  const [attempt, setAttempt] = React.useState(0)
  return <Attempt key={attempt} {...props} onRetry={() => setAttempt((n) => n + 1)} />
}

function Attempt({ className, sound, onPlayer, onRetry, ...options }: RecordingPlayerProps & { onRetry: () => void }) {
  const player = usePlayer(options)
  const title = usePlayerValue(player, (s) => s.title)
  const failed = usePlayerValue(player, (s) => s.status) === "failed"
  const root = React.useRef<HTMLDivElement>(null)
  useKeys(root, player)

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
    <TooltipProvider delayDuration={400}>
      <div
        ref={root}
        // A click on the timeline, or anywhere between the controls, leaves the keys with the player.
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
                <RecordingTransport player={player} sound={sound} />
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
      const scrolls = e.target instanceof Element && e.target.closest("[data-scrolls]")
      if (scrolls && scrolls.scrollHeight > scrolls.clientHeight && /^(Arrow(Up|Down)|Page.*|Home|End| )$/.test(e.key)) return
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

function said(s: PlayerState): string {
  if (s.status === "loading") return "Loading the recording"
  if (s.buffering) return "Waiting for the video"
  return s.flat ? `Flat view. ${s.flat.message}` : ""
}

/** What a screen reader hears of what the picture shows. The running time isn't part of it. */
function Said({ player }: { player: Player | null }) {
  const words = usePlayerValue(player, said)
  return (
    <p role="status" className="sr-only">
      {words}
    </p>
  )
}
