// The app a boot image is made for (crates/emu-hostart/src/boot_profile.rs): what starting it uses of the framework is
// what the image has compiled. It has what most first screens have, and none of an app's own code.
package simee.host

import android.app.Activity
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView

class Sample : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    title = "Sample"
    val list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(48, 200, 48, 48) }
    list.addView(EditText(this).apply { hint = "Search"; inputType = InputType.TYPE_CLASS_TEXT })
    for (i in 1..40) {
      val row = LinearLayout(this).apply { gravity = Gravity.CENTER_VERTICAL }
      row.addView(ImageView(this).apply { setImageResource(android.R.drawable.ic_menu_info_details) })
      row.addView(TextView(this).apply { text = "Row $i: a line of text long enough to need a second one on a phone"; maxLines = 2 }, LinearLayout.LayoutParams(0, -2, 1f))
      row.addView(if (i % 3 == 0) CheckBox(this).apply { isChecked = i % 2 == 0 } else Button(this).apply { text = "Open" })
      list.addView(row)
    }
    val root = FrameLayout(this)
    root.addView(ScrollView(this).apply { addView(list) })
    root.addView(ProgressBar(this).apply { isIndeterminate = false; max = 10; progress = 4 }, FrameLayout.LayoutParams(120, 120, Gravity.BOTTOM or Gravity.END))
    setContentView(root)
    getSharedPreferences("sample", MODE_PRIVATE).edit().putInt("starts", 1).apply()
    list.alpha = 0.5f
    list.animate().alpha(1f).setDuration(200)
  }
}
