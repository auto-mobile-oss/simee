package dev.jasonpearson.automobile.playground

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.app.RemoteInput

/** Takes the text a conversation's Reply action sends ([NotificationFixture]). */
class NotificationReplyReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val kind = NotificationFixture.kind(intent) ?: return
    val results = RemoteInput.getResultsFromIntent(intent) ?: return
    val text = results.getCharSequence(NotificationFixture.KEY_REPLY) ?: return
    NotificationFixture.replied(context, kind, text.toString())
  }
}
