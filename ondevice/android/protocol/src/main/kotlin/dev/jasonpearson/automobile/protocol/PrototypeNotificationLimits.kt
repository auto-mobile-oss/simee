package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonPrimitive

/** The notification limits a runtime enforces, read from the shared contract. */
object PrototypeNotificationLimits {
  private fun limit(name: String): Int =
    PrototypeSpecContract.limits.getValue(name).jsonPrimitive.int

  val maxBytes = limit("MAX_PROTOTYPE_NOTIFICATION_BYTES")
  val maxReplyBytes = limit("MAX_PROTOTYPE_NOTIFICATION_REPLY_BYTES")
  val maxActive = limit("MAX_PROTOTYPE_NOTIFICATIONS_ACTIVE")
  val maxUpdatesPerSecond = limit("MAX_PROTOTYPE_NOTIFICATION_UPDATES_PER_SECOND")
}
