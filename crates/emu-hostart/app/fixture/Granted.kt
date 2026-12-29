// A screen that says which permissions it has, under a dialog it shows before it has a window of its own: that opens the
// settings' screen for one.
package simee.fixture.broadcasts

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.DialogInterface
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import android.os.Environment
import android.provider.Settings
import android.widget.TextView

class Granted : Activity() {
  private fun say() = "files ${Environment.isExternalStorageManager()}, camera ${checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED}"

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val view = TextView(this).apply { setPadding(0, 300, 0, 0) }
    setContentView(view)
    // No lambda: app/build.sh's R8 doesn't know the framework, and leaves out a method that only its interfaces ask for.
    val listener =
      object : DialogInterface.OnClickListener {
        override fun onClick(d: DialogInterface?, which: Int) {
          startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.fromParts("package", packageName, null)))
          view.text = say()
        }
      }
    AlertDialog.Builder(this).setMessage("shown first; ${say()}").setPositiveButton("Settings", listener).show()
  }
}
