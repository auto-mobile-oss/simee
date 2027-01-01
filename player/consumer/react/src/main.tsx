import type { Player } from "@simee/player";
import { SimeePlayer, usePlayerState } from "@simee/player/react";
import { StrictMode, useState } from "react";
import { createRoot } from "react-dom/client";

declare global {
  interface Window {
    player: Player | null;
  }
}

function App() {
  const [player, setPlayer] = useState<Player | null>(null);
  const state = usePlayerState(player);
  // For the browser's console, and for the test.
  window.player = player;
  return (
    <main>
      <h1>{state?.title ?? "Loading"}</h1>
      <SimeePlayer src="/recordings/fold-duo" onPlayer={setPlayer} style={{ height: 640 }} />
    </main>
  );
}

createRoot(document.getElementById("root")!).render(<StrictMode><App /></StrictMode>);
