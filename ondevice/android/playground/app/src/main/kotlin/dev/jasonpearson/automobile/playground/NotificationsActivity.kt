package dev.jasonpearson.automobile.playground

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.widget.Button
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.lifecycle.lifecycleScope
import dev.jasonpearson.automobile.playground.NotificationFixture.Kind
import kotlinx.coroutines.launch

/**
 * Posts a plain notification and conversations, and shows the reply and the tap that came back, for
 * device checks of what the shade does with them. `automobile://notifications` opens it, with no
 * login. The first post asks for the notification permission.
 */
open class NotificationsActivity : AppCompatActivity() {
  private var asked: Kind? = null
  private val permission =
    registerForActivityResult(ActivityResultContracts.RequestPermission()) {
      asked?.let { kind -> NotificationFixture.post(this, kind) }
      asked = null
    }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    setContentView(R.layout.activity_notifications)
    if (savedInstanceState == null) NotificationFixture.kind(intent)?.let(NotificationFixture::opened)
    mapOf(
        R.id.notifications_post_plain to Kind.PLAIN,
        R.id.notifications_post_message to Kind.MESSAGE,
        R.id.notifications_post_group to Kind.GROUP,
        R.id.notifications_post_bubble to Kind.BUBBLE,
      )
      .forEach { (id, kind) -> findViewById<Button>(id).setOnClickListener { post(kind) } }
    findViewById<Button>(R.id.notifications_clear).setOnClickListener {
      NotificationFixture.clear(this)
    }
    lifecycleScope.launch {
      NotificationFixture.state.collect { state ->
        findViewById<TextView>(R.id.notifications_posted).text =
          getString(R.string.notifications_posted, state.posted)
        findViewById<TextView>(R.id.notifications_reply).text =
          getString(R.string.notifications_reply, state.reply)
        findViewById<TextView>(R.id.notifications_opened).text =
          getString(R.string.notifications_opened, state.opened)
      }
    }
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    NotificationFixture.kind(intent)?.let(NotificationFixture::opened)
  }

  private fun post(kind: Kind) {
    val name = Manifest.permission.POST_NOTIFICATIONS
    if (
      Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        ContextCompat.checkSelfPermission(this, name) != PackageManager.PERMISSION_GRANTED
    ) {
      asked = kind
      permission.launch(name)
    } else {
      NotificationFixture.post(this, kind)
    }
  }
}

/** The same screen inside a bubble, which Android embeds only from an activity that allows it. */
class NotificationBubbleActivity : NotificationsActivity()
