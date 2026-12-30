package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import dev.jasonpearson.automobile.protocol.PrototypePushDelivery
import dev.jasonpearson.automobile.protocol.PrototypePushRoute
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import kotlinx.serialization.json.JsonObject

/**
 * A push to an app whose prototype isn't running (#4093). No handler can run, so the system shows
 * the push's alert; a tap on it starts the app, whose `notifications.opened` reads the push's data.
 */
@InternalAutoMobilePrototypeApi
object PrototypeClosedPush {
  /** Throws when the alert can't be posted: no permission, an undeclared or a blocked channel. */
  suspend fun post(
    context: Context,
    spec: PrototypeSpec,
    push: JsonObject,
  ): PrototypePushDelivery.Outcome {
    val app = context.applicationContext ?: context
    // No task to bring back: the tap opens the app as its icon does.
    val source =
      AndroidNotificationSource(app, PrototypeNotificationHub.shared) {
        PrototypeNotificationWindow(taskId = NO_TASK)
      }
    return post(PrototypeNotificationsModule(source, takesPushes = true), spec, push)
  }

  internal suspend fun post(
    module: PrototypeNotificationsModule,
    spec: PrototypeSpec,
    push: JsonObject,
  ): PrototypePushDelivery.Outcome {
    require(module.name in spec.requires?.platform.orEmpty()) {
      "Declare ${module.name} in requires.platform before simulation"
    }
    val outcome =
      PrototypePushDelivery.deliver(
        handled = false,
        payload = push,
        appState = "background",
        route = PrototypePushRoute.SYSTEM,
      )
    val alert =
      requireNotNull(outcome.alert) {
        "the prototype isn't running, and a push without a notification has nothing to show"
      }
    try {
      module.configure(spec)
      module.postPushed(alert, push["data"])
    } finally {
      module.close()
    }
    return outcome
  }

  private const val NO_TASK = -1
}
