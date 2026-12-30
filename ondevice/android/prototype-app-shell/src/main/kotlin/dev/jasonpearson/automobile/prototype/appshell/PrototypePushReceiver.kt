@file:OptIn(InternalAutoMobilePrototypeApi::class)

package dev.jasonpearson.automobile.prototype.appshell

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Base64
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeClosedPush
import dev.jasonpearson.automobile.protocol.PrototypePushDelivery
import dev.jasonpearson.automobile.protocol.PrototypeRuntimeBudget
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/**
 * A simulated push from the host (#4093), whether the app runs or not. The manifest lets only a
 * sender with `DUMP`, which the shell has and no other app gets, reach it. The broadcast's result
 * says what came of the push, in base64 because `am` prints it unescaped.
 */
class PrototypePushReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val id = intent.getStringExtra("id")
    val payload = intent.getStringExtra("push")
    val pending = goAsync()
    CoroutineScope(Dispatchers.Main.immediate).launch {
      val answer = appShellPushAnswer {
        val push =
          Json.parseToJsonElement(
              Base64.decode(requireNotNull(payload) { "no push" }, Base64.DEFAULT).decodeToString(),
            )
            .jsonObject
        deliver(context, requireNotNull(id) { "no prototype id" }, push)
      }
      pending.resultData =
        Base64.encodeToString(answer.toString().encodeToByteArray(), Base64.NO_WRAP)
      pending.finish()
    }
  }

  private suspend fun deliver(context: Context, id: String, push: JsonObject) =
    AndroidAppAttachProcess.running()?.push(id, push)
      ?: PrototypeClosedPush.post(context, stampedSpec(context, id), push)

  private fun stampedSpec(context: Context, id: String) =
    when (
      val read =
        PrototypeSpecValidator.validate(
          checkNotNull(ApkPrototypeSource(context.assets).readSpec()) { "the app has no prototype" },
          budget = PrototypeRuntimeBudget.LARGE,
        )
    ) {
      is PrototypeSpecValidation.Success ->
        read.spec.also { require(it.id == id) { "the app's prototype is ${it.id}, not $id" } }
      is PrototypeSpecValidation.Failure -> error("${read.error.path}: ${read.error.message}")
    }
}

/** `{handled, delivery}`, or `{error}`. */
@Suppress("TooGenericExceptionCaught") // Whatever went wrong is the host's answer.
internal suspend fun appShellPushAnswer(
  deliver: suspend () -> PrototypePushDelivery.Outcome,
): JsonObject =
  try {
    val data = deliver().event.getValue("data").jsonObject
    buildJsonObject {
      put("handled", data.getValue("handled"))
      put("delivery", data.getValue("delivery"))
    }
  } catch (error: CancellationException) {
    throw error
  } catch (error: Exception) {
    buildJsonObject { put("error", error.message ?: error.toString()) }
  }
