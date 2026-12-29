package dev.jasonpearson.automobile.protocol

import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestFactory

/** The fake identity provider's rules (#4094), over the corpus the Swift twin replays. */
class PrototypeAuthSessionTest {
  private fun corpus(name: String): Pair<PrototypeAuthSession.Provider, List<JsonObject>> {
    val file = File(fixtureDirectory().parentFile, "prototype-auth/$name.json")
    val json = Json.parseToJsonElement(file.readText()).jsonObject
    val cases = json.getValue("cases").jsonArray.map { it.jsonObject }
    assertTrue(cases.isNotEmpty())
    return PrototypeAuthSession.Provider.of(json.getValue("auth").jsonObject) to cases
  }

  private fun JsonObject.text(key: String) = getValue(key).jsonPrimitive.content

  @TestFactory
  fun `sign-in corpus`(): List<DynamicTest> {
    val (provider, cases) = corpus("sign-in")
    return cases.map { case ->
      DynamicTest.dynamicTest(case.text("name")) {
        val outcome = case.getValue("outcome").jsonObject
        val error = outcome["error"]?.jsonObject
        val answer =
          if (error != null)
            PrototypeAuthSession.SignIn.Refused(
              PrototypeAuthSession.failure(error.text("code"), error.text("message")),
            )
          else
            PrototypeAuthSession.signIn(
              outcome["result"],
              provider,
              case.text("tokenId"),
              case.getValue("nowMs").jsonPrimitive.long,
            )
        val shown =
          when (answer) {
            is PrototypeAuthSession.SignIn.Refused ->
              buildJsonObject {
                put(
                  "error",
                  buildJsonObject {
                    put("code", answer.failure.code)
                    put("message", answer.failure.message)
                  },
                )
              }
            is PrototypeAuthSession.SignIn.Accepted ->
              buildJsonObject {
                put("session", Json.parseToJsonElement(answer.session.stored()))
                put("result", answer.result)
                put("platform", PrototypeAuthSession.platformState(answer.session))
              }
          }
        assertEquals(JsonObject(case.filterKeys { it in shown.keys + EXPECTED }), shown)
      }
    }
  }

  @TestFactory
  fun `restore corpus`(): List<DynamicTest> {
    val (provider, cases) = corpus("restore")
    return cases.map { case ->
      DynamicTest.dynamicTest(case.text("name")) {
        val restored =
          PrototypeAuthSession.restore(
            case["stored"]?.jsonPrimitive?.content,
            provider,
            case.getValue("nowMs").jsonPrimitive.long,
          )
        val shown =
          when (restored) {
            PrototypeAuthSession.Restored.None -> "none"
            PrototypeAuthSession.Restored.Expired -> "expired"
            PrototypeAuthSession.Restored.Dropped -> "dropped"
            is PrototypeAuthSession.Restored.Valid -> "session"
          }
        assertEquals(case.text("restored"), shown)
        if (restored is PrototypeAuthSession.Restored.Valid)
          assertEquals(
            Json.parseToJsonElement(case.text("stored")),
            Json.parseToJsonElement(restored.session.stored()),
          )
      }
    }
  }

  @Test
  fun `a session prints without its token, and signed out has no user`() {
    val session = PrototypeAuthSession.Session("fake-secret", "u1", 5)
    assertFalse("fake-secret" in session.toString())
    assertEquals(
      buildJsonObject { put("signedIn", false) },
      PrototypeAuthSession.platformState(null),
    )
  }

  @Test
  fun `a block without sessionTtlSeconds lasts an hour`() {
    assertEquals(3_600_000L, corpus("restore").first.ttlMs)
  }

  private companion object {
    val EXPECTED = setOf("session", "result", "platform", "error")
  }
}
