package simee.fixture.broadcasts

import android.app.Activity
import android.app.Service
import android.content.ComponentName
import android.content.Intent
import android.content.ServiceConnection
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.widget.TextView

/** Binds to two services that the manifest puts in other processes: one that starts, and one that throws as it does. */
class Apart : Activity() {
  private lateinit var view: TextView

  private inner class Heard(val name: String) : ServiceConnection {
    override fun onServiceConnected(c: ComponentName, b: IBinder?) = view.append("$name: connected ${b != null}\n")

    override fun onServiceDisconnected(c: ComponentName) = view.append("$name: gone\n")
  }

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    view = TextView(this)
    setContentView(view)
    for (s in listOf(Far::class.java, Broken::class.java))
      view.append("${s.simpleName}: bound ${bindService(Intent(this, s), Heard(s.simpleName), BIND_AUTO_CREATE)}\n")
  }
}

class Far : Service() {
  override fun onBind(i: Intent?): IBinder = Binder()
}

class Broken : Service() {
  override fun onCreate() = error("not in this process")

  override fun onBind(i: Intent?): IBinder = Binder()
}
