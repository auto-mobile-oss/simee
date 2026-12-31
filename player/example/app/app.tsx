// A page of a test dashboard, as a team would build it, around the player from ../../registry. Its recordings are the
// ones that crates/sim-recording's tests read (vite.config.mjs serves them).
import { useEffect, useState } from "react"
import type { Player } from "@simee/player"
import { MoonIcon, SunIcon } from "lucide-react"

import { RecordingPlayer } from "@/components/recording-player/recording-player"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card"
import { cn } from "@/lib/utils"

declare global {
  interface Window {
    /** For the browser's console and the tests. */
    recording?: Player | null
  }
}

// Made up: a recording doesn't say which test it is of.
const RUNS = [
  { name: "fold-duo", test: "Unfolding keeps the list position", suite: "Foldables", passed: false },
  { name: "fold-pixel", test: "The app moves to the inner screen", suite: "Foldables", passed: true },
  { name: "webm", test: "Settings are saved", suite: "Settings", passed: false },
  { name: "audio-pcm", test: "A tone plays", suite: "Media", passed: true, sound: true },
]

interface Manifest {
  device: { name: string; runtime?: string }
  span: { t1_ns: number }
  clock: { origin_unix_ns: number }
}

const params = new URLSearchParams(location.search)
const DATE = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "short", timeZone: "UTC" })

function useManifest(name: string) {
  const [manifest, setManifest] = useState<Manifest | null>(null)
  useEffect(() => {
    const stop = new AbortController()
    fetch(`v1/${name}/manifest.json`, { signal: stop.signal })
      .then((r) => (r.ok ? (r.json() as Promise<Manifest>) : null))
      .then(setManifest, () => {})
    return () => stop.abort()
  }, [name])
  return manifest
}

function ThemeButton() {
  const [dark, setDark] = useState(() => document.documentElement.classList.contains("dark"))
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Dark theme"
      aria-pressed={dark}
      onClick={() => setDark(document.documentElement.classList.toggle("dark"))}
    >
      {dark ? <SunIcon /> : <MoonIcon />}
    </Button>
  )
}

export function App() {
  const [name, setName] = useState(params.get("run") ?? RUNS[0].name)
  const run = RUNS.find((r) => r.name === name) ?? { name, test: name, suite: "–", passed: true }
  const manifest = useManifest(name)
  const facts = [
    ["Suite", run.suite],
    ["Device", manifest?.device.name],
    ["System", manifest?.device.runtime],
    ["Started", manifest && `${DATE.format(manifest.clock.origin_unix_ns / 1e6)} UTC`],
    ["Duration", manifest && `${(manifest.span.t1_ns / 1e9).toFixed(1)} s`],
  ]
  return (
    <div className="min-h-screen">
      <header className="border-b">
        <div className="mx-auto flex h-14 max-w-6xl items-center gap-4 px-4 sm:px-6">
          <span className="font-semibold">Test runs</span>
          <nav aria-label="Runs" className="flex min-w-0 flex-1 gap-1 overflow-x-auto [scrollbar-width:none] max-sm:mask-r-from-75% max-sm:pr-16">
            {RUNS.map((r) => (
              <Button
                key={r.name}
                variant={r.name === name ? "secondary" : "ghost"}
                size="sm"
                aria-current={r.name === name ? "page" : undefined}
                onClick={() => setName(r.name)}
              >
                <span className={cn("size-1.5 rounded-full", r.passed ? "bg-muted-foreground" : "bg-destructive")} />
                {r.name}
              </Button>
            ))}
          </nav>
          <ThemeButton />
        </div>
      </header>
      <main className="mx-auto flex max-w-6xl flex-col gap-6 px-4 py-6 sm:px-6 sm:py-8">
        <div className="flex flex-wrap items-center gap-3">
          <h1 className="text-2xl font-semibold tracking-tight text-balance">{run.test}</h1>
          <Badge variant={run.passed ? "secondary" : "destructive"}>{run.passed ? "Passed" : "Failed"}</Badge>
        </div>
        <dl className="grid grid-cols-2 gap-4 text-sm sm:grid-cols-5">
          {facts.map(([what, value]) => (
            <div key={what}>
              <dt className="text-muted-foreground">{what}</dt>
              <dd className="font-medium">{value ?? "–"}</dd>
            </div>
          ))}
        </dl>
        <Card>
          <CardHeader className="px-4 sm:px-6">
            <CardTitle>
              <h2>Recording</h2>
            </CardTitle>
            <CardDescription>What the device showed and did during the run</CardDescription>
          </CardHeader>
          <CardContent className="px-4 sm:px-6">
            <RecordingPlayer src={`v1/${name}`} sound={run.sound} onPlayer={(p) => (window.recording = p)} />
          </CardContent>
        </Card>
      </main>
    </div>
  )
}
