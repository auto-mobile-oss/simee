"use client";
// The React entry. Nothing here draws React anew for a frame: `usePlayerState` follows what changes now and then, and
// `useTick` gives every frame to a function.
import { type CSSProperties, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { createPlayer } from "./engine.js";
import { mountPlayer } from "./mount.js";
import type { Player, PlayerOptions, PlayerState, Tick } from "./types.js";

export type { Player, PlayerOptions, PlayerState, RecordingSource, Theme, Tick } from "./types.js";

/**
 * Makes a player for `options.src`, and closes it when that changes or the component goes. A source that is an object must
 * stay the same one between renders. The other options are taken over by the player as they change, but for `fetch`, which
 * is read when a player is made.
 */
function useOwn(options: PlayerOptions, make: (o: PlayerOptions) => Player | null): Player | null {
  const [player, setPlayer] = useState<Player | null>(null);
  const latest = useRef({ options, make });
  useEffect(() => {
    latest.current = { options, make };
  });
  const { src, view, theme, muted, volume } = options;
  // By what they say: a page may write them anew at each render, which mustn't take the camera from the viewer's hand.
  const cameras = JSON.stringify([options.camera, options.cameraScript]);
  // What the player was given so far: a change may come in the same commit as the player.
  const taken = useRef<{ player: Player | null; view: unknown; cameras: unknown; theme: unknown; muted: unknown; volume: unknown }>(null);
  useEffect(() => {
    const { options, make } = latest.current;
    const own = make(options);
    taken.current = { player: own, view: options.view, cameras: JSON.stringify([options.camera, options.cameraScript]), theme: options.theme, muted: options.muted, volume: options.volume };
    setPlayer(own);
    return () => {
      own?.dispose();
      setPlayer(null);
    };
  }, [src, !!options.bundle]);
  useEffect(() => {
    const was = taken.current;
    // One that was closed already, whose successor is still to come.
    if (!player || was?.player !== player) return;
    taken.current = { player, view, cameras, theme, muted, volume };
    if (view !== was.view) void player.setView(view ?? "auto");
    if (cameras !== was.cameras) {
      const { camera, cameraScript } = latest.current.options;
      if (cameraScript) player.setCamera({ script: cameraScript });
      if (camera || !cameraScript) player.setCamera(camera ?? "auto");
    }
    if (theme !== was.theme) player.setTheme(theme ?? null);
    if (muted !== was.muted) player.setMuted(muted ?? false);
    if (volume !== was.volume) player.setVolume(volume ?? 1);
  }, [player, view, cameras, theme, muted, volume]);
  return player;
}

/** A player for a page's own layout, which puts `stage` and `timeline` where it wants them; null until it is mounted. */
export function usePlayer(options: PlayerOptions): Player | null {
  return useOwn(options, createPlayer);
}

const none = () => () => {};
const nothing = () => null;

/** What `getState()` says, drawn anew when it changes: a few times a second while playing. */
export function usePlayerState(player: Player | null): PlayerState | null {
  return useSyncExternalStore(player ? player.subscribe : none, player ? player.getState : nothing, nothing);
}

/** Calls `f` in every frame in which the time or the device moved. Change an element in it, not state. */
export function useTick(player: Player | null, f: (t: Tick) => void): void {
  const latest = useRef(f);
  useEffect(() => {
    latest.current = f;
  });
  useEffect(() => player?.onTick((t) => latest.current(t)), [player]);
}

export interface SimeePlayerProps extends PlayerOptions {
  className?: string;
  style?: CSSProperties;
  /** Gets the player once it is there, and null when it goes. */
  onPlayer?: (player: Player | null) => void;
}

/** The whole player with plain controls, as `<simee-player>` has them. */
export function SimeePlayer({ className, style, onPlayer, ...options }: SimeePlayerProps) {
  const host = useRef<HTMLDivElement>(null);
  const player = useOwn(options, (o) => host.current && mountPlayer(host.current, o));
  const tell = useRef(onPlayer);
  useEffect(() => {
    tell.current = onPlayer;
  });
  useEffect(() => {
    if (!player) return;
    tell.current?.(player);
    return () => tell.current?.(null);
  }, [player]);
  return <div ref={host} className={className} style={style} />;
}
