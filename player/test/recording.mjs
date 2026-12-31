// Reads a recording's folder as the player's page does over the network: the files and ranges that the core module names,
// and nothing else. Shared by the tests in built/.
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

/** A recording's files, by their path in it: from a folder, or as given. */
export function folder(root) {
  return (name) => {
    const at = path.join(root, name);
    return existsSync(at) ? new Uint8Array(readFileSync(at)) : undefined;
  };
}

/** Feeds the tracks that `recording.files()` names, `piece` bytes at a time, and shows them. */
export function readTracks(recording, file, piece = Infinity) {
  JSON.parse(recording.files()).forEach(({ path: name, have }, i) => {
    const bytes = file(name);
    if (!bytes) return;
    for (let at = have; at < bytes.length; at += piece) recording.feed(i, at, bytes.subarray(at, at + piece));
    recording.end(i);
  });
  recording.finish();
}

function fetchNeeds(video, needs, file) {
  for (const { file: name, start, end } of JSON.parse(needs)) {
    const bytes = file(name);
    if (!bytes) throw new Error(`no ${name}`);
    video.feed(name, start, bytes.subarray(start, end ?? bytes.length), bytes.length);
  }
}

export function openVideo(core, recording, file, form) {
  const video = new core.Video(recording, form);
  for (let i = 0; !video.open(); i += 1) {
    if (i > 100) throw new Error("the video never opens");
    fetchNeeds(video, video.need(), file);
  }
  return video;
}

/** The answer of `question`, once what it needs was fed; undefined when there is none. */
export function ask(video, file, question) {
  for (let i = 0; i < 1000; i += 1) {
    const found = question(video);
    if (found || video.need() === "[]") return found;
    fetchNeeds(video, video.need(), file);
  }
  throw new Error("the video asks for ever");
}

/** Every frame from the first on, each `[chunk, frame, tNs, keyframe, offset, length, config]`. */
export function* frames(video, file) {
  let at = ask(video, file, (v) => v.frameAt(0));
  if (at) at[1] = 0; // several frames may be at 0, and the last of them is on screen
  while (at) {
    yield at;
    const [chunk, frame] = at;
    at = ask(video, file, (v) => v.next(chunk, frame));
  }
}

/** FNV-1a of 32 bits, as player/core-web/tests/corpus.rs has it. */
export function sum(parts) {
  let h = 0x811c9dc5;
  const text = new TextEncoder();
  for (const part of parts) {
    const bytes = typeof part === "string" ? text.encode(part) : new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    for (const b of bytes) h = Math.imul(h ^ b, 0x01000193);
  }
  return h >>> 0;
}
