package dev.jasonpearson.automobile.protocol

import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestFactory

/** The fake store's session (#4094), over the corpus the Swift twin replays. */
class PrototypeStoreSessionTest {
  private fun fixture(name: String) =
    Json.parseToJsonElement(
        File(fixtureDirectory().parentFile, "prototype-store/$name.json").readText(),
      )
      .jsonObject

  private fun JsonObject.list(key: String) = getValue(key).jsonArray.map { it.jsonObject }

  private fun JsonObject.text(key: String) = getValue(key).jsonPrimitive.content

  private fun JsonObject.long(key: String) = getValue(key).jsonPrimitive.long

  private fun shown(session: PrototypeStoreSession.Session) =
    Json.parseToJsonElement(session.stored())

  private fun outcome(step: JsonObject): PrototypePurchaseOutcome.Outcome {
    val outcome = step.getValue("outcome").jsonObject
    val error = outcome["error"]?.jsonObject
    return if (error != null)
      PrototypeStoreSession.failed(error.text("code"), error.text("message"))
    else PrototypeStoreSession.outcome(outcome["result"], step.text("newId"))
  }

  private fun json(step: PrototypeStoreSession.Step): Map<String, JsonElement> = buildMap {
    put("stored", shown(step.session))
    step.result?.let { put("result", it) }
    step.event?.let { put("event", it) }
    step.failure?.let {
      put(
        "error",
        buildJsonObject {
          put("code", it.code)
          put("message", it.message)
        },
      )
    }
  }

  @TestFactory
  fun `purchase corpus`(): List<DynamicTest> {
    val json = fixture("purchases")
    val catalog = PrototypeStoreSession.Catalog(json.getValue("commerce").jsonObject)
    return json.list("runs").map { run ->
      DynamicTest.dynamicTest(run.text("name")) {
        var session = PrototypeStoreSession.Session()
        for (step in run.list("steps")) {
          val expected = step.filterKeys { it in EXPECTED }
          val actual: Map<String, JsonElement> =
            when (step.text("op")) {
              "buy" ->
                json(
                  PrototypeStoreSession.buy(
                      session,
                      catalog,
                      step.text("productId"),
                      outcome(step),
                      step.long("nowMs"),
                    )
                    .also { session = it.session },
                )
              "simulate" ->
                json(
                  PrototypeStoreSession.simulate(
                      session,
                      catalog,
                      step.getValue("data").jsonObject,
                      step.long("nowMs"),
                    )
                    .also { session = it.session },
                )
              "expire" -> {
                val (left, over) = PrototypeStoreSession.expire(session, step.long("nowMs"))
                session = left
                mapOf("stored" to shown(left), "events" to JsonArray(over))
              }
              else -> {
                session = session.sooner(step.long("ms"))
                mapOf("stored" to shown(session))
              }
            }
          assertEquals(expected, actual, step.text("name"))
        }
      }
    }
  }

  @TestFactory
  fun `restore corpus`(): List<DynamicTest> {
    val json = fixture("restore")
    val catalog = PrototypeStoreSession.Catalog(json.getValue("commerce").jsonObject)
    return json.list("cases").map { case ->
      DynamicTest.dynamicTest(case.text("name")) {
        val parsed = PrototypeStoreSession.parse(case["stored"]?.jsonPrimitive?.content)
        assertEquals("restored" in case, parsed != null)
        if (parsed != null) {
          val (session, over) =
            PrototypeStoreSession.expire(
              PrototypeStoreSession.listed(parsed, catalog),
              case.long("nowMs"),
            )
          assertEquals(case["restored"], shown(session))
          assertEquals(case["events"], JsonArray(over))
        }
      }
    }
  }

  @Test
  fun `the sheet's price line`() {
    val cases = fixture("terms").list("cases")
    assertTrue(cases.isNotEmpty())
    for (case in cases) {
      val item = PrototypeStoreSession.Item(case.getValue("product").jsonObject, "p")
      assertEquals(case.text("terms"), item.terms)
    }
  }

  @Test
  fun `the shown state and a restore carry no end`() {
    val catalog = PrototypeStoreSession.Catalog(fixture("restore").getValue("commerce").jsonObject)
    val session =
      PrototypeStoreSession.buy(
          PrototypeStoreSession.Session(),
          catalog,
          "day_pass",
          PrototypePurchaseOutcome.Outcome.Result("purchased", "t1"),
          0,
        )
        .session
    val held = JsonObject(mapOf("day_pass" to JsonPrimitive("active")))
    assertEquals(held, PrototypeStoreSession.platformState(session)["entitlements"])
    assertEquals(JsonObject(mapOf("entitlements" to held)), PrototypeStoreSession.restored(session))
    assertEquals(
      """{"entitlements":{},"lastTransaction":null}""",
      PrototypeStoreSession.platformState(PrototypeStoreSession.Session()).toString(),
    )
  }

  private companion object {
    val EXPECTED = setOf("stored", "result", "event", "events", "error")
  }
}
