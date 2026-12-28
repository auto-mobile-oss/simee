// A screen that asks for its app's own content provider by each of its names, as AndroidX's FileProvider does.
package simee.fixture.broadcasts

import android.app.Activity
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import android.system.Os
import android.system.OsConstants.F_GETFL
import android.system.OsConstants.F_SETFL
import android.system.OsConstants.O_APPEND
import android.system.OsConstants.O_CREAT
import android.system.OsConstants.O_NONBLOCK
import android.system.OsConstants.O_RDWR
import android.widget.TextView
import android.widget.Toast

class Shared : ContentProvider() {
  override fun onCreate() = true
  override fun query(uri: Uri, columns: Array<String>?, where: String?, values: Array<String>?, order: String?) = null
  override fun getType(uri: Uri) = "text/plain"
  override fun insert(uri: Uri, values: ContentValues?) = null
  override fun delete(uri: Uri, where: String?, values: Array<String>?) = 0
  override fun update(uri: Uri, values: ContentValues?, where: String?, whereValues: Array<String>?) = 0
}

class Sharing : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    // Longer than a screen is waited for: its first layout is still to come after it.
    if (intent.flags and Intent.FLAG_ACTIVITY_CLEAR_TOP != 0) Thread.sleep(1700)
    Toast.makeText(this, "a word", Toast.LENGTH_SHORT).show()
    val said = listOf("simee.fixture.one", "simee.fixture.two", "simee.fixture.none").map {
      packageManager.resolveContentProvider(it, PackageManager.GET_META_DATA)?.metaData?.getString("paths")
    }
    setContentView(TextView(this).apply { text = "PROVIDERS: $said, ${android.os.StatFs("/data").blockSizeLong > 0}, ${flags()}, ${memory()}"; setPadding(0, 300, 0, 0) })
  }
}

/** Whether the system tells of this process's memory and of the phone's. */
private fun Activity.memory(): Boolean {
  val manager = getSystemService(android.app.ActivityManager::class.java)
  val phone = android.app.ActivityManager.MemoryInfo().also(manager::getMemoryInfo)
  return manager.getProcessMemoryInfo(intArrayOf(android.os.Process.myPid())).single().totalPss > 0 && phone.availMem in 1..phone.totalMem && !phone.lowMemory
}

/** Whether the flags to open a file with have Android's numbers, which a library of the app expects, and work with them. */
private fun Activity.flags(): Boolean {
  val file = java.io.File(filesDir, "flags").apply { writeText("kept") }
  val fd = Os.open(file.path, O_RDWR or O_CREAT or O_APPEND, 384)
  Os.fcntlInt(fd, F_SETFL, O_APPEND or O_NONBLOCK)
  val now = libcore.io.Libcore.os.fcntlVoid(fd, F_GETFL)
  Os.close(fd)
  return O_CREAT == 0x40 && O_NONBLOCK == 0x800 && now and (O_APPEND or O_NONBLOCK) == 0xc00 && file.readText() == "kept"
}

/** Shows nothing and starts another screen in a task of its own, as an app's launcher activity often does. */
class Forwarding : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    startActivityIfNeeded(Intent(this, Sharing::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP), 0)
    finish()
  }
}
