package dev.simee.hostart.fixture

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicSecureTextField
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.Button
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.OutlinedTextField
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.unit.dp

/** The Compose screen: text, a button, a text field, a secure field, a switch and a LazyColumn. */
class ComposeScreenActivity : ComponentActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    setContent {
      val context = LocalContext.current
      var clicks by remember { mutableIntStateOf(0) }
      var name by remember { mutableStateOf("") }
      var checked by remember { mutableStateOf(false) }
      var flips by remember { mutableIntStateOf(0) }
      val secret = rememberTextFieldState()
      Column(
        Modifier.fillMaxSize().padding(24.dp).semantics { testTagsAsResourceId = true }
      ) {
        Text("Compose fixture", Modifier.testTag("title"))
        Button(onClick = { clicks++ }, Modifier.testTag("count")) { Text("Clicked $clicks times") }
        OutlinedTextField(
          value = name,
          onValueChange = { name = it },
          label = { Text("Your name") },
          modifier = Modifier.fillMaxWidth().testTag("name"),
        )
        BasicSecureTextField(
          state = secret,
          modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp).testTag("secret"),
        )
        Row {
          Text("Toggle: ${if (checked) "on" else "off"} ($flips flips)")
          Switch(
            checked = checked,
            onCheckedChange = {
              checked = it
              flips++
            },
            modifier = Modifier.testTag("toggle"),
          )
        }
        Button(
          onClick = {
            context.startActivity(
              Intent(context, DetailActivity::class.java).putExtra("item", "from Compose")
            )
          },
          Modifier.testTag("details"),
        ) {
          Text("Open details")
        }
        LazyColumn(Modifier.fillMaxWidth().weight(1f).testTag("list")) {
          items(List(80) { "Row ${it + 1}" }) { row -> Text(row, Modifier.padding(vertical = 12.dp)) }
        }
      }
    }
  }
}
