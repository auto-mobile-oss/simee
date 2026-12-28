package dev.jasonpearson.automobile.ctrlproxy

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

internal class TestTagReaderTest {
  private val asked = mutableListOf<String>()

  private fun ask(key: String): String? {
    asked += key
    return "row_7"
  }

  @Test
  fun `a tag Compose offers is asked for`() {
    val offered = listOf("androidx.compose.ui.semantics.shapeType", TestTagReader.COMPOSE_KEY)
    assertEquals("row_7", TestTagReader().read(emptyMap(), offered, null, ::ask))
    assertEquals(listOf(TestTagReader.COMPOSE_KEY), asked)
  }

  @Test
  fun `nothing is asked when the tag is here already or none is offered`() {
    val offered = listOf(TestTagReader.COMPOSE_KEY)
    val tags = TestTagReader()
    // `testTagsAsResourceId`: the resource id is the tag.
    assertEquals("row_7", tags.read(null, offered, "row_7", ::ask))
    assertEquals("sent", tags.read(mapOf("test-tag" to "sent"), offered, null, ::ask))
    assertNull(tags.read(null, listOf("android.view.accessibility.extra.DATA_TEXT"), null, ::ask))
    assertNull(tags.read(null, null, "app:id/title", ::ask))
    assertEquals(emptyList<String>(), asked)
  }

  @Test
  fun `a blank answer and none are no tag`() {
    val offered = listOf(TestTagReader.COMPOSE_KEY)
    assertNull(TestTagReader().read(null, offered, null) { " " })
    assertNull(TestTagReader().read(null, offered, null) { null })
  }

  @Test
  fun `an app that answers slowly is asked no more once the allowance is spent`() {
    var now = 0L
    val tags = TestTagReader(maxAskMs = 100, nanoTime = { now })
    val slow = { key: String ->
      now += 60_000_000
      ask(key)
    }
    val offered = listOf(TestTagReader.COMPOSE_KEY)
    assertEquals(listOf("row_7", "row_7", null), List(3) { tags.read(null, offered, null, slow) })
    assertEquals(2, asked.size)
  }

  @Test
  fun `a cancelled snapshot asks nothing`() {
    val budget = HierarchySnapshotBudget(HierarchySnapshotOptions(isCancelled = { true }))
    assertNull(budget.testTags.read(null, listOf(TestTagReader.COMPOSE_KEY), null, ::ask))
    assertEquals(emptyList<String>(), asked)
  }
}
