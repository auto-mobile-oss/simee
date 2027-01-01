import type { ErrorCode } from "./types.js";

/** `changed`: a file isn't the one it was. The engine reads the manifest again and never reports it. */
type Code = ErrorCode | "changed";

/**
 * Why the player aborts anything. Not the default reason: Chrome keeps that DOMException, and with it the closed player.
 */
export const CLOSED = "closed";

export class PlayerError extends Error {
  readonly code: Code;

  constructor(code: Code, message: string, cause?: unknown) {
    super(message, { cause });
    this.name = "PlayerError";
    this.code = code;
  }

  /** For the `error` event and the state. */
  get told(): { code: ErrorCode; message: string } {
    return { code: this.code === "changed" ? "fetch" : this.code, message: visible(this.message) };
  }
}

/** `e` with a code: its own when it is the player's or the core module's, else `code`. It stays the cause: see `stops`. */
export function asPlayerError(e: unknown, code: ErrorCode): PlayerError {
  if (e instanceof PlayerError) return e;
  if (!(e instanceof Error)) return new PlayerError(code, String(e));
  if (e.name === "RecordingError") return new PlayerError((e as Error & { code: Code }).code, e.message, e);
  return new PlayerError(code, e.message, e);
}

/**
 * Text from a recording as a page can show it: control characters, and those that turn the direction of the text around
 * them, are written out (`\u{202e}`), so that a row can't pass for another. The joiners stay: emoji
 * and several scripts need them.
 */
export function visible(text: string): string {
  return text.replace(/[\p{Cc}\p{Zl}\p{Zp}\u061c\u200b\u200e\u200f\u202a-\u202e\u2060-\u2069\ufeff]/gu, (c) =>
    c === "\n" || c === "\t" ? c : `\\u{${c.codePointAt(0)!.toString(16)}}`,
  );
}
