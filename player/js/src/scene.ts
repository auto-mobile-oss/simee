// The seam for the 3D view (#6293): the engine asks for a scene, and shows the flat picture when it gets a reason instead.
import type { FlatReason } from "./types.js";

/** Why there is no scene. */
export class Flat extends Error {
  readonly reason: FlatReason;

  constructor(reason: FlatReason, message: string) {
    super(message);
    this.reason = reason;
  }
}

/** Always throws a `Flat` until the 3D view is built: then it loads `loadScene`'s module once there is an adapter. */
export function openScene(): Promise<never> {
  const gpu = (globalThis.navigator as { gpu?: unknown } | undefined)?.gpu;
  return Promise.reject(
    gpu ? new Flat("no-body", "This version of the player has no 3D view yet.") : new Flat("no-webgpu", "This browser has no WebGPU, which the 3D view needs."),
  );
}
