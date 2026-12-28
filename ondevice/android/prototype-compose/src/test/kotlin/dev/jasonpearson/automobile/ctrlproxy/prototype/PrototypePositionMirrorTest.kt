package dev.jasonpearson.automobile.ctrlproxy.prototype

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PrototypePositionMirrorTest {
  private val mirror = PrototypePositionMirror(0.0)

  @Test
  fun `the position is written once and its own echo is no seek`() {
    assertNull(mirror.write(0))
    assertEquals(250.0, mirror.write(250)!!, 0.0)
    assertNull("one write is out until the state shows it", mirror.write(500))
    assertFalse(mirror.changed(250.0))
    assertEquals(500.0, mirror.write(500)!!, 0.0)
  }

  @Test
  fun `another writer's value holds the writes until the player went there`() {
    assertTrue(mirror.changed(4000.0))
    assertNull(mirror.write(250))
    assertTrue("a finger still moving", mirror.changed(5000.0))
    mirror.rested(5000.0)
    assertNull(mirror.write(5000))
    assertEquals(5250.0, mirror.write(5250)!!, 0.0)
  }

  @Test
  fun `a drag back to where it began still seeks`() {
    assertTrue(mirror.changed(4000.0))
    assertTrue(mirror.changed(0.0))
    mirror.rested(0.0)
    assertFalse(mirror.changed(0.0))
  }

  @Test
  fun `a value that came between a write and its echo wins`() {
    mirror.write(250)
    assertTrue(mirror.changed(4000.0))
    mirror.rested(4000.0)
    assertNull(mirror.write(4000))
  }
}
