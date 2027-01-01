import type { PlayerEvents } from "./types.js";

/** Listeners of one kind. One that throws doesn't stop the others. */
export class Listeners<T> {
  readonly #all = new Set<{ f: (e: T) => void }>();

  add(f: (e: T) => void): () => void {
    const one = { f };
    this.#all.add(one);
    return () => void this.#all.delete(one);
  }

  tell(e: T) {
    for (const { f } of [...this.#all]) {
      try {
        f(e);
      } catch (error) {
        // As an exception in a DOM listener: the page's own handling sees it.
        reportError(error);
      }
    }
  }

  get size(): number {
    return this.#all.size;
  }

  clear() {
    this.#all.clear();
  }
}

export class Events {
  // Each has the listeners of its own event: `on` and `emit` say so to the compiler.
  readonly #kinds = new Map<keyof PlayerEvents, unknown>();

  #kind<K extends keyof PlayerEvents>(type: K): Listeners<PlayerEvents[K]> {
    let kind = this.#kinds.get(type) as Listeners<PlayerEvents[K]> | undefined;
    if (!kind) this.#kinds.set(type, (kind = new Listeners()));
    return kind;
  }

  on<K extends keyof PlayerEvents>(type: K, f: (e: PlayerEvents[K]) => void): () => void {
    return this.#kind(type).add(f);
  }

  emit<K extends keyof PlayerEvents>(type: K, e: PlayerEvents[K]) {
    this.#kind(type).tell(e);
  }

  clear() {
    this.#kinds.clear();
  }
}
