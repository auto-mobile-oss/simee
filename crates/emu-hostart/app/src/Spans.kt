// Where a start's time goes, for a host that asks (`sim_core::spans`): this program's own steps, and the sections the
// framework and Compose mark for a device's trace.
package simee.host

import java.io.File

/** The spans of this process, taken while [on]. Off, a span is one look at a field. */
object Spans {
  /** Whether the host asked, which [begin] finds out. */
  @JvmField var on = false

  private lateinit var file: File

  /** Texts of the app's, any of which says its content is there. */
  private var content = emptySet<String>()

  /** Whether the first frame with [content] was seen. */
  private var shown = false

  /**
   * Takes spans from here on when the host left spans.txt in [work] (crates/emu-hostart/src/app.rs), which holds
   * [content], a line each. What ran before is one span, from the first line of the runner.
   */
  fun begin(work: File) {
    val asked = File(work, "spans.txt")
    if (!asked.isFile) return
    content = asked.readLines().filter { it.isNotBlank() }.toSet()
    file = File(work, "spans.jsonl")
    check(Natives.spans(android.os.Trace::class.java)) { "android.os.Trace was not replaced" }
    System.getProperty("simee.began")?.let { Natives.spanSince("runner", it.toLong(), System.nanoTime()) }
    on = true
  }

  /** Runs [step] as the span [name]. */
  inline fun <T> of(name: String, step: () -> T): T {
    if (!on) return step()
    Natives.spanBegin(name)
    try {
      return step()
    } finally {
      Natives.spanEnd()
    }
  }

  /**
   * After a frame was drawn: looks for [content], and has the first frame that shows it rendered, as a screen would.
   * The look is this measurement's own cost, and a span so that it can be taken off.
   */
  fun drawn(screen: Screen) {
    if (!on || shown || content.isEmpty()) return
    shown = of("look") { screen.observe()?.nodes.orEmpty().any { it.first in content } }
    if (shown) of("pixels") { screen.picture() }
  }

  /** Writes what was taken. */
  fun write() {
    if (on) check(Natives.writeSpans(file.path)) { "$file could not be written" }
  }
}
