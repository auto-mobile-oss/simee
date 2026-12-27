package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PrototypePlatform as RuntimePlatform
import java.io.File
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** The fake identity provider (#4094) through a real runtime. */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeAuthModuleTest {
  /** Its error quotes the session, as a careless store's might. */
  private class Store : PrototypeAuthSessionStore {
    val sessions = mutableMapOf<String, String>()
    var broken = false
    var last = ""

    override fun load(id: String) = sessions[id]

    override fun save(id: String, session: String) {
      last = session
      if (broken) error("cannot store $session")
      sessions[id] = session
    }

    override fun delete(id: String): Boolean {
      if (broken) error("cannot delete ${sessions[id]}")
      return sessions.remove(id) != null
    }
  }

  private val spec: PrototypeSpec by lazy {
    val file =
      generateSequence(File(System.getProperty("user.dir")).absoluteFile) { it.parentFile }
        .map { File(it, "test/fixtures/prototype-spec/valid/platform-auth.json") }
        .first { it.isFile }
    (PrototypeSpecValidator.validate(file.readText()) as PrototypeSpecValidation.Success).spec
  }

  private inner class Shown(
    val test: TestScope,
    store: Store,
    private val spec: PrototypeSpec = this@PrototypeAuthModuleTest.spec,
  ) {
    val events = mutableListOf<PrototypeEvent>()
    val warnings = mutableListOf<String>()
    private var sequence = 0L
    val runtime =
      PrototypeRuntime(
          spec,
          sink = { events += it },
          clock = { test.testScheduler.currentTime },
          nextSequence = { ++sequence },
          requestScope = test.backgroundScope,
          platform =
            RuntimePlatform(
              listOf(
                PrototypeAuthModule(
                  store,
                  nowMs = { test.testScheduler.currentTime },
                  ids = { SECRET },
                  warn = { warnings += it },
                ),
              ),
            ),
          warn = { warnings += it },
        )
        .also { it.startPlatformModules() }

    val platform
      get() = runtime.current.platformState["auth"]

    val data
      get() = checkNotNull(runtime.current.spec.data)

    val chooser
      get() = runtime.signInChooser?.value

    suspend fun call(call: String, into: String? = null) {
      runtime.handle(
        PrototypeInteraction.Tap(
          listOf(PrototypePlatformAction(call, into = into, statusKey = "signInStatus")),
        ),
      )
      test.runCurrent()
    }

    suspend fun signIn(account: String, into: String? = null) {
      call("auth.signIn", into)
      checkNotNull(chooser).choose(account)
      test.runCurrent()
    }

    fun outcomes() =
      events
        .filter { it.name == PrototypePlatform.CALL_EVENT_NAME }
        .map { event ->
          val payload = checkNotNull(event.payload).jsonObject
          payload["error"]?.jsonObject?.getValue("code")?.jsonPrimitive?.content
            ?: payload.getValue("outcome").jsonPrimitive.content
        }

    fun delivered() =
      events
        .filter { it.name == PrototypePlatform.DELIVERED_EVENT_NAME }
        .map { checkNotNull(it.payload).jsonObject }

    /** Everything a host, a log or a spec could read. */
    fun visible() =
      listOf(
          events.toString(),
          warnings.toString(),
          runtime.current.toString(),
          runtime.publicState.toString(),
          runtime.feedbackLog.snapshot().toString(),
          runtime.platformRuntimeReport(PrototypePlatformReport.Runtime.CTRL_PROXY).toString(),
        )
        .joinToString("\n")
  }

  private val signedOut = buildJsonObject { put("signedIn", false) }

  private fun signedIn(userId: String) = buildJsonObject {
    put("signedIn", true)
    put("userId", userId)
  }

  @Test
  fun `the chooser lists the spec's accounts and the picked one signs in`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    assertEquals(signedOut, shown.platform)
    shown.call("auth.signIn")
    assertEquals(listOf("u1", "u2"), shown.chooser?.accounts?.map { it.id })
    // It waits for the user, past the default deadline of other calls.
    advanceTimeBy(600_000)
    checkNotNull(shown.chooser).choose("u2")
    runCurrent()
    assertNull(shown.chooser)
    assertEquals(signedIn("u2"), shown.platform)
    assertEquals(
      Json.parseToJsonElement(
        """{"userId":"u2","name":"Grace Hopper","email":"grace@example.com"}""",
      ),
      shown.data["session"],
    )
    assertEquals(setOf(spec.id), store.sessions.keys)
    assertEquals(listOf("success"), shown.outcomes())
  }

  @Test
  fun `a relaunch restores the session before anything runs, and its end is an event`() = runTest {
    val store = Store()
    Shown(this, store).run {
      signIn("u1")
      runtime.close()
    }
    assertEquals(1, store.sessions.size)
    val again = Shown(this, store)
    assertEquals(signedIn("u1"), again.platform)
    // /data is not restored: a spec that wants it lists it in storage.keys.
    assertEquals(JsonObject(emptyMap()), again.data["session"])
    advanceTimeBy(3_600_000)
    runCurrent()
    assertEquals(signedOut, again.platform)
    assertEquals(PrototypeScalar.BooleanValue(true), again.runtime.current.state["expired"])
    assertEquals(1, again.delivered().size)
    assertFalse("simulated" in again.delivered().single())
    assertTrue(store.sessions.isEmpty())
  }

  @Test
  fun `a session that ended while away is reported at the next launch, once`() = runTest {
    val store = Store()
    Shown(this, store).run {
      signIn("u1")
      runtime.close()
    }
    advanceTimeBy(3_600_000)
    val again = Shown(this, store)
    runCurrent()
    assertEquals(signedOut, again.platform)
    assertEquals(1, again.delivered().size)
    again.runtime.close()
    val third = Shown(this, store)
    runCurrent()
    assertTrue(third.delivered().isEmpty())
  }

  @Test
  fun `cancelling keeps the session there was, and one chooser opens at a time`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.signIn("u1")
    shown.call("auth.signIn")
    shown.call("auth.signIn")
    assertEquals(listOf("success", "too_many_in_flight"), shown.outcomes())
    // Back answers the sheet, not the prototype.
    assertTrue(shown.runtime.hasPoppableStack())
    assertEquals(null, shown.runtime.backPreview())
    shown.runtime.handle(PrototypeInteraction.Back)
    runCurrent()
    assertFalse(shown.runtime.hasPoppableStack())
    assertEquals("cancelled", shown.outcomes().last())
    assertTrue(shown.runtime.current.active)
    assertEquals(signedIn("u1"), shown.platform)
    assertEquals(1, store.sessions.size)
  }

  @Test
  fun `signing out removes the session and what the sign-in wrote`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.signIn("u1", into = "/data/who")
    assertTrue("who" in shown.data)
    shown.call("auth.signOut", into = "/data/who")
    assertFalse("who" in shown.data)
    assertEquals(signedOut, shown.platform)
    assertTrue(store.sessions.isEmpty())
    // Nothing to remove is no failure.
    shown.call("auth.signOut", into = "/data/who")
    assertEquals(listOf("success", "success", "success"), shown.outcomes())
  }

  @Test
  fun `queued outcomes sign in for real or fail with a code the contract keeps`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    for (outcome in
      listOf(
        """{"result":{"userId":"u2"}}""",
        """{"result":{"userId":"u9"}}""",
        """{"error":{"code":"unavailable","message":"offline"}}""",
        """{"error":{"code":"timeout"}}""",
      )) shown.runtime.queueCallOutcome("auth.signIn", Json.parseToJsonElement(outcome).jsonObject)
    repeat(4) {
      shown.call("auth.signIn")
      assertNull(shown.chooser)
    }
    assertEquals(
      listOf("success", "platform_error", "unavailable", "platform_error"),
      shown.outcomes(),
    )
    assertEquals(signedIn("u2"), shown.platform)
    assertEquals(1, store.sessions.size)
  }

  @Test
  fun `the host can end a session, and only one there is`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    val none = JsonObject(emptyMap())
    fun refusal(data: JsonObject) = runCatching {
      runBlocking { shown.runtime.simulatePlatformEvent("auth.sessionExpired", data) }
    }
      .exceptionOrNull()
      ?.message
      .orEmpty()
    assertTrue(refusal(none).startsWith("invalid_args: nobody is signed in"))
    shown.signIn("u1")
    assertTrue(refusal(buildJsonObject { put("at", 1) }).startsWith("invalid_args:"))
    assertTrue(shown.runtime.simulatePlatformEvent("auth.sessionExpired", none))
    assertEquals(signedOut, shown.platform)
    assertEquals(true, shown.delivered().single().getValue("simulated").jsonPrimitive.boolean)
    assertTrue(store.sessions.isEmpty())
  }

  @Test
  fun `a refused write or store signs nobody in`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    // `/data/session` is an object, so a list index under it can't be written.
    shown.signIn("u1", into = "/data/session/missing/deep")
    assertEquals(listOf("platform_error"), shown.outcomes())
    assertEquals(signedOut, shown.platform)
    assertTrue(store.sessions.isEmpty())
    store.broken = true
    shown.signIn("u1")
    assertEquals("platform_error", shown.outcomes().last())
    assertEquals(signedOut, shown.platform)
    assertEquals(JsonObject(emptyMap()), shown.data["session"])
  }

  @Test
  fun `clearing the storage signs out the prototype on screen and no other`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.signIn("u1")
    store.sessions["other"] = "x"
    assertEquals(1, PrototypeAuthSessions.clear("other", store))
    runCurrent()
    assertEquals(signedIn("u1"), shown.platform)
    assertEquals(1, PrototypeAuthSessions.clear(spec.id, store))
    runCurrent()
    assertEquals(signedOut, shown.platform)
    assertEquals(0, PrototypeAuthSessions.clear(spec.id, store))
    shown.runtime.close()
  }

  @Test
  fun `the token is in the store and nowhere else`() = runTest {
    val store = Store()
    val shown = Shown(this, store)
    shown.signIn("u1")
    assertTrue(SECRET in store.last)
    store.broken = true
    shown.signIn("u2")
    shown.call("auth.signOut")
    assertEquals(listOf("success", "platform_error", "platform_error"), shown.outcomes())
    shown.runtime.simulatePlatformEvent("auth.sessionExpired", JsonObject(emptyMap()))
    runCurrent()
    // The sign-in, the sign-out and the expiry each met a store that quotes the token.
    assertEquals(3, shown.warnings.size)
    assertFalse(SECRET in shown.visible())
    shown.runtime.close()
    store.broken = false
    val again = Shown(this, store)
    assertEquals(signedIn("u1"), again.platform)
    assertFalse(SECRET in again.visible())
  }

  @Test
  fun `the secure store keeps the session apart from the prototype's own values`() {
    val values =
      object : PrototypeSecureValueStore {
        val saved = mutableMapOf<String, PrototypeStoredValues>()

        override fun load(id: String) = saved[id]

        override fun save(id: String, stored: PrototypeStoredValues) {
          saved[id] = stored
        }

        override fun delete(id: String) = saved.remove(id)?.values?.size ?: 0
      }
    val own = PrototypeStoredValues(1, mapOf("state:token" to JsonPrimitive("mine")))
    values.save("vault", own)
    val store = SecurePrototypeAuthSessionStore { values }
    assertNull(store.load("vault"))
    store.save("vault", "session")
    assertEquals("session", store.load("vault"))
    assertEquals(own, values.load("vault"))
    assertTrue(store.delete("vault"))
    assertFalse(store.delete("vault"))
    assertEquals(own, values.load("vault"))
  }

  private companion object {
    const val SECRET = "token-private-4094"
  }
}
