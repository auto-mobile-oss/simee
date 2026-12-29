package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import java.io.File
import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/**
 * `audioRecorder.start` in a host that can show Android's dialog (#5704). What a recording does
 * afterwards is in CtrlProxy's tests, through its controller.
 */
class PrototypeRecorderPermissionTest {
  @get:Rule val folder = TemporaryFolder()
  private val dialog = FakePrototypePermissionsSource()
  private var allowed = false
  private var opened = 0

  private val microphone =
    object : PrototypeMicrophone {
      override fun granted() = allowed

      override fun record(file: File, onFailed: () -> Unit): PrototypeMicrophoneRecording {
        opened++
        return object : PrototypeMicrophoneRecording {
          override fun peak() = 0.0

          override fun finish() = Unit

          override fun release() = Unit
        }
      }
    }

  private fun TestScope.recorder(asks: Boolean = true) =
    PrototypeAudioRecorderModule(
        microphone,
        PrototypeRecordingFiles(folder.root),
        { _, _, _, _ -> null },
        { null },
        EmptyCoroutineContext,
        { testScheduler.currentTime },
        permission = dialog.takeIf { asks },
      )
      .session(backgroundScope)

  private fun call(name: String) = PlatformCall("1", "audioRecorder.$name", JsonObject(emptyMap()))

  /** What the runtime does with a call: the prompt first, then the call unless it was refused. */
  private suspend fun PrototypeAudioRecorderModule.run(name: String) =
    authorize(call(name)) ?: call(call(name))

  private fun PlatformCallResult.code() = (this as? PlatformCallResult.Failure)?.error?.code

  private fun PrototypeAudioRecorderModule.status() =
    (state.value["status"] as JsonPrimitive).content

  @Test
  fun `allowing the dialog starts the recording`() = runTest {
    dialog.outcomes = flow {
      allowed = true
      emit(PrototypePermissionOutcome.Status(PrototypePermissionState.GRANTED))
    }
    val recorder = recorder()
    assertTrue(recorder.run("start") is PlatformCallResult.Success)
    assertEquals(listOf("recording", "1", "1"), listOf(recorder.status(), "$opened", "${dialog.requests}"))
    recorder.run("cancel")
    assertTrue(recorder.run("start") is PlatformCallResult.Success)
    assertEquals("a grant is asked for once", 1, dialog.requests)
    recorder.detach()
  }

  @Test
  fun `a refusal is permission_denied, in the state too`() = runTest {
    val recorder = recorder()
    for (state in
      listOf(
        PrototypePermissionState.NOT_DETERMINED,
        PrototypePermissionState.DENIED,
        PrototypePermissionState.BLOCKED,
      )) {
      dialog.outcomes = flowOf(PrototypePermissionOutcome.Status(state))
      val refused = recorder.run("start") as PlatformCallResult.Failure
      assertEquals(PlatformErrorCode.PERMISSION_DENIED, refused.error.code)
      assertFalse(refused.error.message, "CtrlProxy" in refused.error.message)
      assertEquals("permission_denied", recorder.status())
    }
    assertEquals(0, opened)
  }

  @Test
  fun `a permission that can't be asked for, and another open dialog, say so`() = runTest {
    val recorder = recorder()
    dialog.outcomes =
      flowOf(PrototypePermissionOutcome.Status(PrototypePermissionState.UNAVAILABLE))
    assertEquals(PlatformErrorCode.UNAVAILABLE, recorder.run("start").code())
    assertEquals("unavailable", recorder.status())
    dialog.outcomes = flowOf(PrototypePermissionOutcome.Busy)
    assertEquals(PlatformErrorCode.TOO_MANY_IN_FLIGHT, recorder.run("start").code())
    assertEquals(0, opened)
  }

  @Test
  fun `closing the prototype ends the wait`() = runTest {
    dialog.outcomes = flow { awaitCancellation() }
    val recorder = recorder()
    val asking = async(start = CoroutineStart.UNDISPATCHED) { recorder.run("start") }
    testScheduler.runCurrent()
    assertEquals(1, dialog.requests)
    recorder.detach()
    assertEquals(PlatformErrorCode.CANCELLED, asking.await().code())
    assertTrue(dialog.closed)
    assertNull("a closed one asks nobody", recorder.authorize(call("start")))
  }

  @Test
  fun `only start asks, only on screen, and only where a dialog can open`() = runTest {
    val recorder = recorder()
    recorder.run("stop")
    recorder.run("cancel")
    recorder.onForeground(false)
    assertEquals(PlatformErrorCode.UNAVAILABLE, recorder.run("start").code())
    assertEquals(PlatformErrorCode.PERMISSION_DENIED, recorder(asks = false).run("start").code())
    assertEquals(0, dialog.requests)
  }
}
