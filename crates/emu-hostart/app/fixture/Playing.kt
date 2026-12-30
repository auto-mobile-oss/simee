// A screen that holds a media session, whose service only a module of the framework knows how to find, and says that something reads it.
package simee.fixture.broadcasts

import android.app.Activity
import android.media.MediaRouter2
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Bundle
import android.widget.TextView

class Playing : Activity() {
  private var session: MediaSession? = null

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    session = MediaSession(this, "fixture").apply {
      setPlaybackState(PlaybackState.Builder().setState(PlaybackState.STATE_PAUSED, 0, 1f).build())
      isActive = true
    }
    setContentView(TextView(this).apply { text = "SESSION: ${session?.isActive} ${MediaRouter2.getInstance(this@Playing).systemController.selectedRoutes.map { "${it.name} ${it.isSystemRoute}" }}, accessible ${getSystemService(android.view.accessibility.AccessibilityManager::class.java).isEnabled}"; setPadding(0, 300, 0, 0) })
  }

  override fun onDestroy() {
    session?.release()
    super.onDestroy()
  }
}
