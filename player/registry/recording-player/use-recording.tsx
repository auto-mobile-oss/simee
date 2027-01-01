"use client"

import * as React from "react"
import type { Player, PlayerState } from "@simee/player"

const never = () => () => {}

/**
 * One part of what the player says of itself, or null without a player. A component is drawn anew only when that part
 * changes: the time in the state moves with every step of a drag. `pick` gives a value of the state, or text or a number made from it, never a new object.
 */
export function usePlayerValue<T>(player: Player | null, pick: (state: PlayerState) => T): T | null {
  const subscribe = React.useCallback((f: () => void) => (player ? player.subscribe(f) : never()), [player])
  return React.useSyncExternalStore(
    subscribe,
    () => (player ? pick(player.getState()) : null),
    () => null
  )
}

/** Does what a key does in the player, for a button that stands for it. */
export function press(player: Player | null, key: string, shiftKey = false) {
  player?.key(new KeyboardEvent("keydown", { key, shiftKey, cancelable: true }))
}

/** A time as the player writes it: `m:ss.cc`. */
export function clock(ns: number): string {
  const cs = Math.floor(ns / 1e7)
  const two = (n: number) => String(n).padStart(2, "0")
  return `${Math.floor(cs / 6000)}:${two(Math.floor(cs / 100) % 60)}.${two(cs % 100)}`
}

/** Before the browser paints; on a server, where there is nothing to do and React would warn, an effect that never runs. */
const useBeforePaint = typeof window === "undefined" ? React.useEffect : React.useLayoutEffect

/** Puts one of the player's own elements, its picture or its timeline, into the page. */
export function PlayerElement({ element, ...props }: React.ComponentProps<"div"> & { element: HTMLElement | undefined }) {
  const host = React.useRef<HTMLDivElement>(null)
  useBeforePaint(() => {
    if (!element) return
    host.current?.append(element)
    return () => element.remove()
  }, [element])
  return <div ref={host} {...props} />
}

// SPDX-License-Identifier: Apache-2.0
// From simee, https://github.com/auto-mobile-oss/simee (player/registry), under the Apache License 2.0.
