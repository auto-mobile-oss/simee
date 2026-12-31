package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.*
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PrototypePlatform as RuntimePlatform
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

/** A real provider's sign-in (#4094) through a runtime: the token reaches the store and no more. */
@OptIn(ExperimentalCoroutinesApi::class)
class PrototypeAuthOAuthModuleTest {
  private class Store : PrototypeModuleStore {
    val sessions = mutableMapOf<String, String>()

    override fun load(id: String) = sessions[id]

    override fun save(id: String, text: String) {
      sessions[id] = text
    }

    override fun delete(id: String) = sessions.remove(id) != null
  }

  private val spec =
    """{"id":"oauth-unit","window":{"placement":{"type":"fullscreen"}},"data":{},
    "state":{"status":""},"requires":{"platform":["auth"]},
    "auth":{"provider":"oauth","clientId":"a",
      "authorizationEndpoint":"https://id.example.test/authorize",
      "tokenEndpoint":"https://id.example.test/token",
      "tokenAudience":["https://api.example.test"]},
    "root":{"type":"text","text":"hi"}}"""
      .let { (PrototypeSpecValidator.validate(it) as PrototypeSpecValidation.Success).spec }

  private fun TestScope.shown(store: Store, flow: PrototypeOAuthFlow?, log: MutableList<String>) =
    PrototypeRuntime(
        spec,
        sink = { log += it.toString() },
        clock = { testScheduler.currentTime },
        nextSequence = { log.size.toLong() },
        requestScope = backgroundScope,
        platform =
          RuntimePlatform(
            listOf(
              PrototypeAuthModule(
                store,
                nowMs = { testScheduler.currentTime },
                warn = { log += it },
                oauth = flow,
              ),
            ),
          ),
        warn = { log += it },
      )
      .also { it.startPlatformModules() }

  private suspend fun TestScope.signIn(runtime: PrototypeRuntime) {
    runtime.handle(
      PrototypeInteraction.Tap(
        listOf(PrototypePlatformAction("auth.signIn", statusKey = "status")),
      ),
    )
    runCurrent()
  }

  @Test
  fun theTokenIsStoredAndNowhereElse() = runTest {
    val store = Store()
    val log = mutableListOf<String>()
    val runtime =
      shown(
        store,
        { PrototypeOAuthResult.SignedIn(PrototypeOAuth.Token(SECRET, 600)) },
        log,
      )
    signIn(runtime)
    assertTrue(SECRET in store.sessions.getValue("oauth-unit"))
    assertEquals("""{"signedIn":true}""", runtime.current.platformState["auth"].toString())
    assertEquals("""{"signedIn":true}""", runtime.current.spec.data?.get("session").toString())
    assertFalse(SECRET in runtime.current.toString())
    assertFalse(log.any { SECRET in it })
  }

  @Test
  fun aFailedSignInStoresNothing() = runTest {
    val store = Store()
    val log = mutableListOf<String>()
    val runtime =
      shown(store, { PrototypeOAuthResult.Failed(PlatformErrorCode.CANCELLED, "no") }, log)
    signIn(runtime)
    assertTrue(store.sessions.isEmpty())
    assertEquals("""{"signedIn":false}""", runtime.current.platformState["auth"].toString())
  }

  @Test
  fun withoutAStampedAppThereIsNoRealSignIn() = runTest {
    val store = Store()
    val log = mutableListOf<String>()
    val runtime = shown(store, null, log)
    signIn(runtime)
    assertTrue(store.sessions.isEmpty())
    assertNull(runtime.signInChooser?.value)
    assertTrue(log.toString(), log.any { "unavailable" in it })
  }

  private companion object {
    const val SECRET = "s3cr3t-access-token"
  }
}
