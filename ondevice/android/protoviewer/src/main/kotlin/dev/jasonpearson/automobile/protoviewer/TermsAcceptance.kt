package dev.jasonpearson.automobile.protoviewer

import android.content.SharedPreferences
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit

/**
 * Version of the terms a user accepts (`res/raw/terms_of_use.txt`); raise it when they change
 * materially, so every user accepts the new text before their next share (#4065).
 */
internal const val TERMS_VERSION = 1

/** Whether the user accepted the terms of use. Sharing asks; importing never does. */
interface TermsAcceptance {
  /** True once the user accepted [TERMS_VERSION] or later. */
  fun accepted(): Boolean

  fun accept()
}

class SharedPreferencesTermsAcceptance(
  private val preferences: SharedPreferences,
  private val version: Int = TERMS_VERSION,
) : TermsAcceptance {
  override fun accepted(): Boolean = preferences.getInt(ACCEPTED_VERSION, 0) >= version

  override fun accept() {
    preferences.edit { putInt(ACCEPTED_VERSION, version) }
  }

  private companion object {
    const val ACCEPTED_VERSION = "accepted_terms_version"
  }
}

/** Not persisted: the default for services built without storage, so nothing is pre-accepted. */
class MemoryTermsAcceptance : TermsAcceptance {
  @Volatile private var accepted = false

  override fun accepted(): Boolean = accepted

  override fun accept() {
    accepted = true
  }
}

/** Holds the share that waits for the terms; the library shows the dialog while one does. */
internal class FirstShareTerms(private val terms: TermsAcceptance) {
  var waiting: LibraryEntry? by mutableStateOf(null)
    private set

  /** True when [entry] may be shared now; otherwise it waits for [accept]. */
  fun request(entry: LibraryEntry): Boolean {
    if (terms.accepted()) return true
    waiting = entry
    return false
  }

  /** Records the acceptance and returns the entry that waited for it. */
  fun accept(): LibraryEntry? {
    val entry = waiting ?: return null
    terms.accept()
    waiting = null
    return entry
  }

  /** Shares nothing and records nothing, so the next share asks again. */
  fun cancel() {
    waiting = null
  }
}
