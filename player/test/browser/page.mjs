// What the browser tests call, as `window.page`. It counts the decoders and frames that are open.
import * as player from "@simee/player";
import * as hooks from "@simee/player/react";
import { createElement, StrictMode, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";

const open = { decoders: 0, frames: 0, most: 0 };
const NativeDecoder = globalThis.VideoDecoder;
globalThis.VideoDecoder = class extends NativeDecoder {
  #open = true;
  constructor(o) {
    super({
      error: (e) => {
        this.#shut();
        o.error(e);
      },
      output: (frame) => {
        open.frames++;
        open.most = Math.max(open.most, open.frames);
        const close = frame.close.bind(frame);
        let closed = false;
        frame.close = () => {
          if (!closed) open.frames--;
          closed = true;
          close();
        };
        o.output(frame);
      },
    });
    open.decoders++;
  }
  #shut() {
    if (this.#open) open.decoders--;
    this.#open = false;
  }
  close() {
    this.#shut();
    super.close();
  }
};

const violations = [];
document.addEventListener("securitypolicyviolation", (e) => violations.push(`${e.violatedDirective} ${e.blockedURI}`));
const errors = [];
addEventListener("error", (e) => errors.push(e.message));
addEventListener("unhandledrejection", (e) => errors.push(`unhandled: ${e.reason}`));

const host = document.getElementById("host");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** The number that crates/sim-recording/examples/make_corpus.rs drew in a picture: a row of cells, black and white. */
function numberIn(canvas) {
  const [CELLS, CELL_H] = [19, 16];
  const { width: w, height: h } = canvas;
  const size = Math.floor((w - 24) / CELLS / 2) * 2;
  const left = Math.floor((w - CELLS * size) / 4) * 2;
  const y = Math.floor((h - 48) / 2) * 2 + CELL_H / 2;
  const g = canvas.getContext("2d");
  const cells = Array.from({ length: CELLS }, (_, i) => g.getImageData(left + (i + 0.5) * size, y, 1, 1).data.slice(0, 3).reduce((s, v) => s + v, 0) / 3);
  if (cells[0] < 190 || cells[1] > 65 || cells.some((c) => c > 65 && c < 190)) return null;
  return cells.slice(3).reduce((n, c) => n * 2 + (c > 127 ? 1 : 0), 0);
}

/** A player whose events are kept, and which is `ready` or has failed. */
async function mount(options, { wait = true } = {}) {
  const p = player.mountPlayer(host, { view: "2d", ...options });
  const events = [];
  for (const type of ["ready", "select", "viewchange", "error"]) p.on(type, (e) => events.push([type, e]));
  const one = {
    p,
    events,
    glasses: () => [...p.stage.querySelectorAll("canvas")].map((c) => ({
      label: c.getAttribute("aria-label"), opacity: c.style.opacity, number: numberIn(c), width: c.getBoundingClientRect().width,
    })),
    until: async (f, ms = 10_000) => {
      for (const end = performance.now() + ms; !f(p.getState()); await sleep(10)) {
        if (performance.now() > end) throw new Error(`not so after ${ms} ms: ${f} in ${JSON.stringify(p.getState())}`);
      }
    },
  };
  if (wait) await one.until((s) => s.status !== "loading");
  return one;
}

window.page = { player, hooks, react: { createElement, StrictMode, createRoot, useEffect, useRef, useState }, open, violations, errors, host, sleep, mount, numberIn };
