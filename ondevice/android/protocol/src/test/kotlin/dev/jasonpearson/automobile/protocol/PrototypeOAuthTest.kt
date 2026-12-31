package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

/** OAuth 2.0 with PKCE as data (#4094): where a token may go, and that nothing here prints it. */
class PrototypeOAuthTest {
  private val block =
    Json.parseToJsonElement(
        """{"provider":"oauth","clientId":"app 1","scopes":["read","write"],
        "authorizationEndpoint":"https://id.example.test/authorize",
        "tokenEndpoint":"https://id.example.test/token",
        "tokenAudience":["https://API.example.test:443","http://127.0.0.1:8765"]}""",
      )
      .jsonObject
  private val config = checkNotNull(PrototypeOAuth.Config.of(block))
  private val redirect = "amp-news://oauth/callback"

  @Test
  fun onlyDeclaredOriginsAreAllowed() {
    assertTrue(config.allows("https://api.example.test/me?x=1"))
    assertTrue(config.allows("http://127.0.0.1:8765/me"))
    listOf(
        "http://api.example.test/me",
        "https://api.example.test.evil.test/me",
        "https://api.example.test:444/me",
        "https://api.example.test@evil.test/me",
        "https://evil.test\\@api.example.test/me",
        "http://127.0.0.1:8766/me",
        "http://10.0.2.2:8765/me",
        "file:///etc/hosts",
      )
      .forEach { assertFalse(config.allows(it), it) }
  }

  @Test
  fun cleartextIsForThisDeviceOnly() {
    assertEquals(
      "http://localhost:80".removeSuffix(":80"),
      PrototypeOAuth.origin("http://localhost/a"),
    )
    assertNull(PrototypeOAuth.origin("http://example.test/token"))
    assertNull(PrototypeOAuth.origin("http://192.168.0.2/token"))
    assertNull(PrototypeOAuth.origin("http://127.0.0.2/token"))
  }

  @Test
  fun theChallengeIsRfc7636s() {
    assertEquals(
      "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
      PrototypeOAuth.challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
    )
  }

  @Test
  fun theUrlsCarryTheCodeFlow() {
    val url = PrototypeOAuth.authorizationUrl(config, redirect, "s", "v")
    assertTrue(
      url.startsWith("https://id.example.test/authorize?response_type=code&client_id=app+1&"),
    )
    assertTrue("code_challenge_method=S256" in url && "scope=read+write" in url)
    assertFalse("code_verifier" in url)
    val form = PrototypeOAuth.tokenRequest(config, redirect, "c", "v")
    assertTrue("grant_type=authorization_code" in form && "code_verifier=v" in form)
    assertFalse("client_secret" in form)
  }

  @Test
  fun aRedirectIsTakenOnlyWithItsState() {
    fun read(query: String) = PrototypeOAuth.redirect("$redirect?$query", redirect, "s")
    assertEquals("c d", (read("code=c%20d&state=s") as PrototypeOAuth.Redirect.Code).code)
    assertEquals(PrototypeOAuth.Redirect.Denied, read("error=access_denied&state=s"))
    assertEquals(PrototypeOAuth.Redirect.Unrelated, read("code=c&state=other"))
    assertEquals(PrototypeOAuth.Redirect.Unrelated, read("code=c"))
    assertEquals(PrototypeOAuth.Redirect.Unrelated, read("code=c&state=s&state=s"))
    assertTrue(read("state=s") is PrototypeOAuth.Redirect.Refused)
    assertEquals(
      PrototypeOAuth.Redirect.Unrelated,
      PrototypeOAuth.redirect("amp-news://oauth/callbackx?code=c&state=s", redirect, "s"),
    )
  }

  @Test
  fun onlyABearerTokenIsKept() {
    val token =
      checkNotNull(
        PrototypeOAuth.token(
          200,
          """{"access_token":"abc.def","token_type":"Bearer","expires_in":120}""",
        ),
      )
    assertEquals(120, token.expiresInSeconds)
    assertFalse("abc.def" in token.toString())
    assertNull(PrototypeOAuth.token(400, """{"access_token":"a","token_type":"Bearer"}"""))
    assertNull(PrototypeOAuth.token(200, """{"access_token":"a","token_type":"mac"}"""))
    assertNull(PrototypeOAuth.token(200, """{"access_token":"a\r\nX: y","token_type":"bearer"}"""))
    assertNull(PrototypeOAuth.token(200, "not json"))
  }

  @Test
  fun anEchoedTokenIsRemoved() {
    val body = Json.parseToJsonElement("""{"authorization":"Bearer t0k","t0k":["t0k",1]}""")
    assertFalse("t0k" in PrototypeOAuth.scrub(body, "t0k").toString())
  }

  @Test
  fun aSessionIsBoundToItsServers() {
    val provider = PrototypeAuthSession.Provider.of(block)
    val session =
      checkNotNull(
        PrototypeAuthSession.signedIn(PrototypeOAuth.Token("t0k", 60), provider, nowMs = 1000),
      )
    assertEquals(61_000, session.expiresAtMs)
    assertEquals("t0k", session.bearer(config, 2000))
    assertNull(session.bearer(config, 61_000))
    val moved = config.copy(audience = config.audience + "https://evil.test")
    assertNull(session.bearer(moved, 2000))
    assertTrue(
      PrototypeAuthSession.restore(session.stored(), provider, 2000)
        is PrototypeAuthSession.Restored.Valid,
    )
    assertEquals(
      PrototypeAuthSession.Restored.Dropped,
      PrototypeAuthSession.restore(session.stored(), provider.copy(oauth = moved), 2000),
    )
    assertFalse("t0k" in session.toString())
    assertEquals("""{"signedIn":true}""", PrototypeAuthSession.platformState(session).toString())
  }

  @Test
  fun theProvidersTakeTheirOwnFields() {
    fun path(auth: String) =
      PrototypeAuthRules.blockError(
          Json.parseToJsonElement("""{"requires":{"platform":["auth"]},"auth":$auth}""").jsonObject,
        )
        ?.path
    assertNull(path(block.toString()))
    assertEquals("auth.accounts", path("""{"provider":"fake"}"""))
    assertEquals("auth.clientId", path("""{"provider":"fake","accounts":[],"clientId":"a"}"""))
    assertEquals("auth.tokenEndpoint", path("""{"provider":"oauth","authorizationEndpoint":"x"}"""))
    assertEquals("auth.accounts", path("""{"provider":"oauth","accounts":[]}"""))
  }
}
