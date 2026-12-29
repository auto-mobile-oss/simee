package dev.jasonpearson.automobile.protoviewer

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class TermsAcceptanceTest {
  private val preferences =
    ApplicationProvider.getApplicationContext<Context>()
      .getSharedPreferences("terms-acceptance-test", Context.MODE_PRIVATE)
      .also { it.edit().clear().commit() }

  @Test
  fun startsUnacceptedAndPersistsAcceptance() {
    assertFalse(SharedPreferencesTermsAcceptance(preferences).accepted())
    SharedPreferencesTermsAcceptance(preferences).accept()
    assertTrue(SharedPreferencesTermsAcceptance(preferences).accepted())
  }

  @Test
  fun newerTermsVersionAsksAgain() {
    SharedPreferencesTermsAcceptance(preferences, version = 1).accept()
    val newer = SharedPreferencesTermsAcceptance(preferences, version = 2)
    assertFalse(newer.accepted())
    newer.accept()
    assertTrue(SharedPreferencesTermsAcceptance(preferences, version = 1).accepted())
  }

  @Test
  fun theFirstShareWaitsAndLaterOnesDoNot() {
    val share = FirstShareTerms(MemoryTermsAcceptance())
    assertFalse(share.request(Fixtures.entry()))
    assertEquals(Fixtures.entry(), share.waiting)
    assertEquals(Fixtures.entry(), share.accept())
    assertNull(share.waiting)
    assertTrue(share.request(Fixtures.entry()))
    assertNull(share.waiting)
  }

  @Test
  fun cancelAcceptsNothingAndTheNextShareAsksAgain() {
    val terms = MemoryTermsAcceptance()
    val share = FirstShareTerms(terms)
    assertFalse(share.request(Fixtures.entry()))
    share.cancel()
    assertNull(share.waiting)
    assertNull(share.accept())
    assertFalse(terms.accepted())
    assertFalse(share.request(Fixtures.entry()))
    assertEquals(Fixtures.entry(), share.waiting)
  }
}
