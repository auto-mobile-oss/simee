"use client"

import * as React from "react"
import type { Player } from "@simee/player"
import { LoaderCircleIcon, RotateCwIcon, TriangleAlertIcon } from "lucide-react"

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { cn } from "@/lib/utils"

import { RecordingSoundNote } from "./recording-volume"
import { PlayerElement, usePlayerValue } from "./use-recording"

/** The picture, and in its place what there is to say when there is none. */
export function RecordingStage({ player, onRetry, className }: { player: Player | null; onRetry?: () => void; className?: string }) {
  const status = usePlayerValue(player, (s) => s.status) ?? "loading"
  const error = usePlayerValue(player, (s) => s.error)
  const buffering = usePlayerValue(player, (s) => s.buffering)
  const live = usePlayerValue(player, (s) => s.live)
  const blank = usePlayerValue(player, (s) => s.status === "ready" && s.video.length === 0) ?? false
  const solid = usePlayerValue(player, (s) => s.view) === "3d"
  return (
    <div
      data-slot="recording-stage"
      aria-busy={status === "loading"}
      className={cn(
        "relative overflow-hidden rounded-lg border bg-muted/40 has-[[role=group]:focus-visible]:border-ring has-[[role=group]:focus-visible]:ring-[3px] has-[[role=group]:focus-visible]:ring-ring/50",
        className
      )}
    >
      <PlayerElement element={player?.stage} className={cn("absolute inset-0 *:outline-none", status === "failed" && "invisible")} />
      {status === "loading" && (
        <Waiting className="absolute inset-0 justify-center text-sm">Loading the recording</Waiting>
      )}
      {blank && (
        // The 3D device can be seen without a picture on its screen; flat, there is only a black box.
        <p
          className={cn(
            "pointer-events-none absolute flex text-sm text-muted-foreground",
            solid ? "inset-x-0 bottom-0 justify-center p-3" : "inset-px items-center justify-center rounded-lg bg-muted"
          )}
        >
          {live ? "This recording has no video yet" : "This recording has no video"}
        </p>
      )}
      {buffering && (
        <Waiting className="absolute right-3 bottom-3 rounded-md border bg-background px-2 py-1 text-xs">Waiting for the video</Waiting>
      )}
      {status === "ready" && (
        // Beside the words for the video, never under them.
        <RecordingSoundNote player={player} className={cn("absolute bottom-3 left-3 max-w-[calc(100%-1.5rem)]", buffering && "bottom-12")} />
      )}
      {live && status === "ready" && (
        <Badge variant="outline" className="absolute top-3 left-3 bg-background">
          <span className="size-1.5 rounded-full bg-destructive" />
          Still recording
        </Badge>
      )}
      {status === "failed" && (
        <div className="absolute inset-0 grid place-items-center overflow-auto p-4">
          <Alert variant="destructive" className="max-w-md">
            <TriangleAlertIcon />
            <AlertTitle>The recording can’t be played</AlertTitle>
            <AlertDescription>
              <p className="min-w-0 break-words">{error?.message}</p>
              {onRetry && (
                <Button variant="outline" size="sm" className="mt-2 text-foreground" onClick={onRetry}>
                  <RotateCwIcon />
                  Try again
                </Button>
              )}
            </AlertDescription>
          </Alert>
        </div>
      )}
    </div>
  )
}

/** Its words are for the eye: `RecordingPlayer` tells a screen reader the same once. */
function Waiting({ className, children }: { className?: string; children: React.ReactNode }) {
  return (
    <div aria-hidden className={cn("pointer-events-none flex items-center gap-2 text-muted-foreground", className)}>
      <LoaderCircleIcon className="size-4 animate-spin motion-reduce:animate-none" />
      {children}
    </div>
  )
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
