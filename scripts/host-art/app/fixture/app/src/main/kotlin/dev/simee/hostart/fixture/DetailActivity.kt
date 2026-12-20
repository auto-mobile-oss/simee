package dev.simee.hostart.fixture

import android.app.Activity
import android.os.Bundle
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView

/** The second screen: shows what the first sent and goes back with a button or Back. */
class DetailActivity : Activity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val column = LinearLayout(this).apply {
      orientation = LinearLayout.VERTICAL
      gravity = Gravity.CENTER
      setPadding(48, 48, 48, 48)
    }
    column.addView(TextView(this).apply {
      text = "Details"
      textSize = 32f
    })
    column.addView(TextView(this).apply {
      text = intent.getStringExtra("item") ?: "(no item)"
      textSize = 22f
    })
    column.addView(Button(this).apply {
      text = "Close"
      setOnClickListener { finish() }
    })
    setContentView(column)
  }
}
