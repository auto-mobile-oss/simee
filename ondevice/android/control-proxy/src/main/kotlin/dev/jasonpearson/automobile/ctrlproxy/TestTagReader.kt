package dev.jasonpearson.automobile.ctrlproxy

import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityNodeInfo

/**
 * Reads nodes' test tags for one snapshot.
 *
 * Compose doesn't send a tag with its node. It names the key among the extras the node offers and
 * fills it in for a reader that asks, one call into the app for each tagged node. An app that hangs
 * holds each call for seconds, so once the calls have taken [maxAskMs] together, or the snapshot is
 * cancelled, no more are made.
 */
internal class TestTagReader(
  private val isCancelled: () -> Boolean = { false },
  private val maxAskMs: Long = MAX_ASK_MS,
  private val nanoTime: () -> Long = System::nanoTime,
) {
  private var askedNanos = 0L

  /** The tag of [node], whose extras as sent are [sent]. */
  fun read(node: AccessibilityNodeInfo, sent: Map<String, String>?): String? {
    val offered = if (Build.VERSION.SDK_INT >= 26) node.availableExtraData else null
    return read(sent, offered, node.viewIdResourceName) { key ->
      if (Build.VERSION.SDK_INT >= 26 && node.refreshWithExtraData(key, Bundle())) {
        node.extras?.get(key)?.toString()
      } else {
        null
      }
    }
  }

  /**
   * The tag [sent] with a node, else the one it [offered], through [ask]. With
   * `testTagsAsResourceId` a Compose node's [resourceId] is its tag (Compose gives its nodes no
   * other), so nothing is asked.
   */
  fun read(
    sent: Map<String, String>?,
    offered: List<String>?,
    resourceId: String?,
    ask: (String) -> String?,
  ): String? {
    fromExtras(sent)?.let {
      return it
    }
    val key = offeredKey(offered) ?: return null
    if (key == COMPOSE_KEY && resourceId != null) return resourceId
    if (isCancelled() || askedNanos >= maxAskMs * NANOS_PER_MS) return null
    val start = nanoTime()
    return try {
      ask(key)?.takeIf { it.isNotBlank() }
    } finally {
      askedNanos += nanoTime() - start
    }
  }

  companion object {
    /** The key Compose offers `Modifier.testTag` under. */
    const val COMPOSE_KEY = "androidx.compose.ui.semantics.testTag"
    const val MAX_ASK_MS = 1_000L
    private const val NANOS_PER_MS = 1_000_000L

    private val KEYS =
      listOf(
        COMPOSE_KEY,
        "androidx.compose.ui.semantics.TestTag",
        "androidx.compose.ui.testTag",
        "testTag",
        "test-tag",
      )

    fun fromExtras(extras: Map<String, String>?): String? {
      if (extras.isNullOrEmpty()) return null
      return KEYS.firstNotNullOfOrNull { key -> extras[key]?.takeIf { it.isNotBlank() } }
        ?: extras.entries.firstOrNull { it.key.contains("testtag", ignoreCase = true) }?.value
    }

    private fun offeredKey(offered: List<String>?): String? = offered?.let { keys ->
      KEYS.firstOrNull { it in keys }
        ?: keys.firstOrNull { it.contains("testtag", ignoreCase = true) }
    }
  }
}
