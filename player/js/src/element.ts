import { mountPlayer } from "./mount.js";
import type { Player, ViewSetting } from "./types.js";

const viewOf = (name: string | null): ViewSetting => (name === "2d" || name === "3d" ? name : "auto");

/** `<simee-player>`: `player` is null while the element has no `src` or isn't in a page. */
export interface SimeePlayerElement extends HTMLElement {
  readonly player: Player | null;
}

/**
 * Defines `<simee-player src="…" view="2d" muted>` for a page without React: the picture, the timeline and plain controls.
 * With `bundle`, `src` is a bundle's address. Does nothing when the page has the tag already.
 */
export function defineSimeePlayer(tag = "simee-player"): void {
  if (customElements.get(tag)) return;
  // Here, not at the top: a server that imports this has no `HTMLElement`.
  customElements.define(tag, class extends HTMLElement implements SimeePlayerElement {
    static readonly observedAttributes = ["src", "bundle", "view", "muted"];
    #player: Player | null = null;

    get player(): Player | null {
      return this.#player;
    }

    connectedCallback() {
      if (getComputedStyle(this).display === "inline") this.style.display = "block";
      this.#open();
    }

    disconnectedCallback() {
      // Moving an element takes it out of the page for a moment.
      queueMicrotask(() => {
        if (!this.isConnected) this.#close();
      });
    }

    attributeChangedCallback(name: string, before: string | null, now: string | null) {
      if (before === now) return;
      if (name === "src" || name === "bundle") {
        this.#close();
        // Out of the page it opens once it is back in.
        if (this.isConnected) this.#open();
      } else if (name === "muted") this.#player?.setMuted(now !== null);
      else void this.#player?.setView(viewOf(now));
    }

    #open() {
      const src = this.getAttribute("src");
      if (!src || this.#player) return;
      this.#player = mountPlayer(this, { src, bundle: this.hasAttribute("bundle"), view: viewOf(this.getAttribute("view")), muted: this.hasAttribute("muted") });
    }

    #close() {
      this.#player?.dispose();
      this.#player = null;
    }
  });
}
