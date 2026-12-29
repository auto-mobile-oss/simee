package dev.jasonpearson.automobile.junit

import java.io.File

/**
 * A plan's text, and the file it is when it is one on disk: a test resource can also be an entry of
 * a jar, which has no file (auto-mobile#19141).
 */
internal class PlanSource(val text: String, val file: File?) {
  companion object {
    /** The plan at [planPath]: a test resource first, else a path; null when there is neither. */
    fun find(
      planPath: String,
      classLoader: ClassLoader? = Thread.currentThread().contextClassLoader,
    ): PlanSource? {
      val resource = classLoader?.getResource(planPath)
      if (resource != null) {
        val text = resource.openStream().use { it.readBytes().decodeToString() }
        return PlanSource(text, if (resource.protocol == "file") File(resource.toURI()) else null)
      }
      val file = File(planPath)
      return if (file.exists()) PlanSource(file.readText(), file.absoluteFile) else null
    }
  }
}
