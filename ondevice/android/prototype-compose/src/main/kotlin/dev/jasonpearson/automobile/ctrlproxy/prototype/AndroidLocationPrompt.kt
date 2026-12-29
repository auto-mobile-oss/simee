package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.Manifest
import androidx.activity.ComponentActivity
import kotlinx.coroutines.flow.first

/**
 * Asks for location with the Activity's permission dialog (#5556). A precise reading asks for fine
 * and coarse together, which Android 12 and later require, so the user can still allow only an
 * approximate location; an approximate reading asks for coarse alone. [PrototypePromptSlot] is the
 * one the Activity's other permission sources have, so only one dialog opens at a time.
 */
class AndroidLocationPrompt
internal constructor(
  private val sources: Map<PrototypeLocationAccuracy, PrototypePermissionsSource>,
) : PrototypeLocationPrompt {
  constructor(
    activity: ComponentActivity,
    slot: PrototypePromptSlot,
  ) : this(
    PrototypeLocationAccuracy.entries.associateWith {
      AndroidPermissionsSource(activity, slot, locationPermissions(it))
    },
  )

  override suspend fun request(accuracy: PrototypeLocationAccuracy): PrototypePermissionOutcome =
    sources.getValue(accuracy).request().first()

  override fun session(): PrototypeLocationPrompt =
    AndroidLocationPrompt(sources.mapValues { it.value.session() })

  override fun close() = sources.values.forEach { it.close() }
}

internal fun locationPermissions(accuracy: PrototypeLocationAccuracy): List<String> =
  when (accuracy) {
    PrototypeLocationAccuracy.PRECISE ->
      listOf(
        Manifest.permission.ACCESS_FINE_LOCATION,
        Manifest.permission.ACCESS_COARSE_LOCATION,
      )
    PrototypeLocationAccuracy.APPROXIMATE -> listOf(Manifest.permission.ACCESS_COARSE_LOCATION)
  }
