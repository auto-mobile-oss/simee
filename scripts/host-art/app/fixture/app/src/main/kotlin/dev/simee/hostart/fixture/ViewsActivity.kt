package dev.simee.hostart.fixture

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.ListView
import android.widget.Switch
import android.widget.TextView

/** One Activity of plain Views: a title, text fields, a switch, buttons and a scrolling list. */
class ViewsActivity : Activity() {
  private var flips = 0

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    setContentView(R.layout.views_activity)

    val status = findViewById<TextView>(R.id.status)
    findViewById<Button>(R.id.save).setOnClickListener {
      status.text = "Saved: " + findViewById<EditText>(R.id.name).text
    }
    findViewById<Button>(R.id.details).setOnClickListener {
      startActivity(Intent(this, DetailActivity::class.java).putExtra("item", "from the button"))
    }
    findViewById<Switch>(R.id.toggle).setOnCheckedChangeListener { _, _ ->
      flips++
      findViewById<TextView>(R.id.flips).text = "flips: $flips"
    }
    val list = findViewById<ListView>(R.id.list)
    list.adapter =
      ArrayAdapter(this, android.R.layout.simple_list_item_1, List(80) { "Item ${it + 1}" })
    list.setOnItemClickListener { _, _, position, _ ->
      startActivity(Intent(this, DetailActivity::class.java).putExtra("item", "Item ${position + 1}"))
    }
  }
}
