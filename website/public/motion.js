// The home page's loops. The page draws each as a box with a still (#loop-fold, #loop-inspect:
// Rune's canvas can't hold a video); this lays a muted video over the box and follows it through
// layout, resize and Rune's hand-over, as live.js does. Under reduced motion the stills stay.
const loops = [["loop-fold", "fold"], ["loop-inspect", "inspect"]]

function start() {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return
  const slots = loops.filter(([id]) => document.getElementById(id))
  if (!slots.length) return
  const layer = document.createElement("div")
  layer.style.cssText = "position:absolute;left:0;top:0;width:0;height:0;z-index:10;pointer-events:none"
  layer.setAttribute("aria-hidden", "true")
  document.body.appendChild(layer)
  const videos = slots.map(([id, name]) => {
    const video = document.createElement("video")
    Object.assign(video, { muted: true, loop: true, playsInline: true, preload: "none" })
    video.style.cssText = "position:absolute;object-fit:contain;visibility:hidden"
    for (const type of ["webm", "mp4"]) {
      const source = document.createElement("source")
      Object.assign(source, { src: `/loops/${name}.${type}`, type: `video/${type}` })
      video.appendChild(source)
    }
    video.addEventListener("playing", () => { video.style.visibility = "visible" })
    layer.appendChild(video)
    return { id, video }
  })
  // Fetch and play a loop only while its box is near the screen.
  const near = new IntersectionObserver((entries) => {
    for (const e of entries) {
      const v = videos.find((v) => v.video === e.target)
      if (e.isIntersecting) v.video.play().catch(() => {})
      else v.video.pause()
    }
  }, { rootMargin: "200px" })
  const place = () => {
    for (const { id, video } of videos) {
      const r = document.getElementById(id)?.getBoundingClientRect()
      if (!r) continue
      Object.assign(video.style, { left: `${r.left + scrollX}px`, top: `${r.top + scrollY}px`, width: `${r.width}px`, height: `${r.height}px` })
    }
  }
  place()
  for (const { video } of videos) near.observe(video)
  addEventListener("resize", place)
  document.addEventListener("runepresent", () => requestAnimationFrame(place))
  new ResizeObserver(place).observe(document.body)
}

if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", start)
else start()
