// The app's PendingIntents.
package simee.host

import android.app.Activity
import android.app.ActivityManager
import android.app.PendingIntent
import android.app.compat.CompatChanges
import android.content.IIntentReceiver
import android.content.IIntentSender
import android.content.Intent
import android.os.IBinder
import com.android.internal.os.IResultReceiver

/**
 * The app's PendingIntents, as an ActivityManager keeps them: one for each kind, request and intent, handed out again
 * to whoever asks for the same, and sent as its maker would send it. Nothing here outlives the run.
 */
class Pending(private val app: App, private val stack: Stack, private val running: Running) {
  /** What two have to share to be one: the intent as `filterEquals` has it, and the flags that aren't about finding it. */
  private class Key(val type: Int, val feature: String?, val activity: IBinder?, val who: String?, val request: Int, val intent: Intent?, val resolved: String?, val flags: Int) {
    fun same(o: Key) =
      type == o.type && feature == o.feature && activity === o.activity && who == o.who && request == o.request && resolved == o.resolved && flags == o.flags &&
        (intent?.filterEquals(o.intent) ?: (o.intent == null))
  }

  private class Kept(val key: Key, var intents: List<Intent>, var types: List<String?>) {
    lateinit var sender: IIntentSender
    var canceled = false
    val listeners = ArrayList<IResultReceiver>()
  }

  private val all = ArrayList<Kept>()

  private fun of(sender: Any?) = (sender as? IIntentSender)?.asBinder().let { b -> gone.find { it.sender.asBinder() === b } ?: all.find { it.sender.asBinder() === b } }

  /** The canceled ones an app still holds. */
  private val gone = ArrayList<Kept>()

  private fun cancel(k: Kept) {
    if (k.canceled) return
    k.canceled = true
    all -= k
    gone += k
    k.listeners.forEach { it.send(Activity.RESULT_CANCELED, null) }
    k.listeners.clear()
  }

  /** The arguments are getIntentSenderWithFeature's. */
  @Synchronized
  private fun get(a: Array<out Any?>): IIntentSender? {
    if (a[1] != app.name) throw SecurityException("Permission Denial: getIntentSender() from pid=${android.os.Process.myPid()}, uid=${app.info.uid}, (need uid=-1) is not allowed to send as package ${a[1]}")
    val intents = (a[6] as Array<*>?).orEmpty().map { Intent(it as Intent) }
    val types = (a[7] as Array<*>?).orEmpty().map { it as String? }
    val flags = a[8] as Int
    fun asked(flag: Int) = flags and flag != 0
    if (a[0] == ActivityManager.INTENT_SENDER_ACTIVITY_RESULT && !stack.has(a[3])) return null
    if (intents.any { PendingIntent.isNewMutableDisallowedImplicitPendingIntent(flags, it, false) } && a[0] != ActivityManager.INTENT_SENDER_ACTIVITY_RESULT && CompatChanges.isChangeEnabled(NAMED)) {
      throw IllegalArgumentException("${app.name}: Targeting U+ (version 34 and above) disallows creating or retrieving a PendingIntent with FLAG_MUTABLE, an implicit Intent within and without FLAG_NO_CREATE and FLAG_ALLOW_UNSAFE_IMPLICIT_INTENT for security reasons.")
    }
    val key = Key(a[0] as Int, a[2] as String?, a[3] as IBinder?, a[4] as String?, a[5] as Int, intents.lastOrNull(), types.lastOrNull(), flags and HOW.inv())
    val now = all.find { it.key.same(key) }
    if (now != null) {
      if (!asked(PendingIntent.FLAG_CANCEL_CURRENT)) {
        if (asked(PendingIntent.FLAG_UPDATE_CURRENT) && now.key.intent != null) {
          now.key.intent.replaceExtras(intents.last())
          now.intents = intents.dropLast(1) + now.key.intent
          now.types = types
        }
        return now.sender
      }
      cancel(now)
    }
    if (asked(PendingIntent.FLAG_NO_CREATE)) return now?.sender
    val made = Kept(key, intents, types)
    val sends = mapOf<String, Answer>("send" to { b -> send(made, b[0] as Int, b[1] as Intent?, b[2] as String?, b[4] as IIntentReceiver?, b[5] as String?); null })
    made.sender = Fake(sends).implement(IIntentSender::class.java, sends) as IIntentSender
    all += made
    return made.sender
  }

  /** [to] is the activity a result goes to, with [who] and [request], and [mask] the flags of the intent it sets to [set]. */
  @Synchronized
  private fun send(
    k: Kept, code: Int, more: Intent?, moreType: String?, then: IIntentReceiver?, permission: String?,
    to: IBinder? = null, who: String? = null, request: Int = -1, mask: Int = 0, set: Int = 0,
  ): Int {
    if (k.canceled) return ActivityManager.START_CANCELED
    if (k.key.flags and PendingIntent.FLAG_ONE_SHOT != 0) cancel(k)
    val intent = k.key.intent?.let(::Intent) ?: Intent()
    var type = k.key.resolved
    if (k.key.flags and PendingIntent.FLAG_IMMUTABLE == 0) {
      if (more != null && intent.fillIn(more, k.key.flags) and Intent.FILL_IN_DATA != 0) type = moreType
      val may = mask and GRANTS.inv()
      intent.flags = intent.flags and may.inv() or (set and may)
    }
    var told = then == null
    val answer = when (k.key.type) {
      ActivityManager.INTENT_SENDER_ACTIVITY ->
        if (k.intents.size > 1) k.intents.dropLast(1).plus(intent).zip(k.types.dropLast(1) + type).map { (i, t) -> stack.start(i, t, to, who, request) }.min()
        else stack.start(intent, type, to, who, request)
      ActivityManager.INTENT_SENDER_ACTIVITY_RESULT -> 0.also { stack.result(k.key.activity, k.key.who, k.key.request, code, intent) }
      ActivityManager.INTENT_SENDER_BROADCAST -> running.broadcasts.send(intent, type, then, code, listOfNotNull(permission), then != null).also { if (it == 0) told = true }
      else -> 0.also { running.startOwn(intent) }
    }
    if (!told) then!!.performReceive(Intent(intent), 0, null, null, false, false, 0)
    return answer
  }

  private fun known(sender: Any?) = of(sender) ?: throw IllegalArgumentException("Bad PendingIntent object")

  val answers: Map<String, Answer> =
    mapOf(
      "getIntentSenderWithFeature" to { a -> get(a) },
      "cancelIntentSender" to { a -> synchronized(this) { of(a[0])?.let(::cancel) }; null },
      "sendIntentSender" to { a -> send(known(a[1]), a[3] as Int, a[4] as Intent?, a[5] as String?, a[6] as IIntentReceiver?, a[7] as String?) },
      "getInfoForIntentSender" to { a -> synchronized(this) { of(a[0]) }.let { ActivityManager.PendingIntentInfo(it?.let { app.name }, it?.let { app.info.uid } ?: -1, it != null && it.key.flags and PendingIntent.FLAG_IMMUTABLE != 0, it?.key?.type ?: 0) } },
      // Whether it can still be canceled: one that is gone tells nobody.
      "registerIntentSenderCancelListenerEx" to { a -> synchronized(this) { of(a[0])?.takeUnless { it.canceled }?.listeners?.add(a[1] as IResultReceiver) ?: false } },
      "unregisterIntentSenderCancelListener" to { a -> synchronized(this) { of(a[0])?.listeners?.removeAll { it.asBinder() === (a[1] as IResultReceiver).asBinder() } }; null },
    )

  /** The activity task manager's part. */
  val tasks: Map<String, Answer> =
    mapOf(
      "startActivityIntentSender" to { a ->
        send(known(a[1]), 0, a[3] as Intent?, a[4] as String?, null, null, a[5] as IBinder?, a[6] as String?, a[7] as Int, a[8] as Int, a[9] as Int)
      },
    )

  private companion object {
    /** PendingIntent.BLOCK_MUTABLE_IMPLICIT_PENDING_INTENT, from Android 14 on. */
    const val NAMED = 236704164L
    const val HOW = PendingIntent.FLAG_NO_CREATE or PendingIntent.FLAG_CANCEL_CURRENT or PendingIntent.FLAG_UPDATE_CURRENT

    /** Intent.IMMUTABLE_FLAGS: what an intent gives leave to, which its sender can't change. */
    const val GRANTS =
      Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
        Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
  }
}
