package dev.jasonpearson.automobile.protocol

import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestFactory

/** The simulated peripherals (#4095) replay the fixtures the Swift twin and the host replay. */
class PrototypeBleSimulatorTest {
  private fun fixture(name: String): JsonObject =
    Json.parseToJsonElement(File(fixtureDirectory(), "ble/$name.json").readText()).jsonObject

  private fun JsonObject.text(key: String) = getValue(key).jsonPrimitive.content

  @Test
  fun `one value limit holds in the contract and the codecs`() {
    assertEquals(PrototypeBleEvents.limit("VALUE_BYTES"), PrototypeBleCodecs.MAX_VALUE_BYTES)
  }

  @TestFactory
  fun `shared events are read or refused with the same words`(): List<DynamicTest> =
    fixture("events").getValue("cases").jsonArray.map { raw ->
      val case = raw.jsonObject
      DynamicTest.dynamicTest(case.text("name")) {
        val refused =
          runCatching {
            PrototypeBleEvents.read(case.text("event"), case.getValue("data").jsonObject)
          }
            .exceptionOrNull()
        assertEquals(case["error"]?.jsonPrimitive?.content, refused?.message)
      }
    }

  @TestFactory
  fun `shared scripts play the same way`(): List<DynamicTest> =
    fixture("simulator").getValue("scripts").jsonArray.map { raw ->
      val script = raw.jsonObject
      DynamicTest.dynamicTest(script.text("name")) {
        val simulator = PrototypeBleSimulator()
        script.getValue("steps").jsonArray.forEachIndexed { index, step ->
          play(simulator, step.jsonObject, "step $index")
        }
      }
    }

  private fun play(simulator: PrototypeBleSimulator, step: JsonObject, at: String) {
    when {
      "state" in step -> assertEquals(step["state"], simulator.state, at)
      "simulate" in step -> {
        val outcome = runCatching {
          simulator.simulate(step.text("simulate"), step.getValue("data").jsonObject)
        }
        val refused = step["refused"]?.jsonPrimitive?.content
        assertEquals(refused, outcome.exceptionOrNull()?.message, at)
        if (refused == null) assertEquals(step["delivered"], outcome.getOrNull() ?: JsonNull, at)
      }
      else -> {
        val call = step.text("call")
        val args = step.getValue("args").jsonObject
        // Every call of a script is one the runtime would let through.
        assertNull(PrototypePlatformCalls.argumentsError(call, args)?.message, at)
        assertEquals(
          JsonObject(step.filterKeys { it == "result" || it == "error" }),
          simulator.call(call.substringAfter('.'), args).json(),
          at,
        )
      }
    }
  }

  private fun PrototypeBleSimulator.Answer.json(): JsonElement = buildJsonObject {
    when (val answer = this@json) {
      is PrototypeBleSimulator.Answer.Value -> put("result", answer.value)
      is PrototypeBleSimulator.Answer.Failure ->
        putJsonObject("error") {
          put("code", answer.code)
          put("message", answer.reason)
        }
    }
  }

  @Test
  fun `scanning holds until every scan ends and an old scan ends nothing newer`() {
    val simulator = PrototypeBleSimulator()
    simulator.simulate("ble.adapter", buildJsonObject { put("state", "on") })
    fun scanning() = simulator.state.text("scanning")
    val first = simulator.beginScan()
    val second = simulator.beginScan()
    simulator.endScan(first)
    assertEquals("true", scanning())
    simulator.clear()
    assertEquals("false", scanning())
    val third = simulator.beginScan()
    simulator.endScan(second)
    assertEquals("true", scanning())
    simulator.endScan(third)
    assertEquals("false", scanning())
  }
}
