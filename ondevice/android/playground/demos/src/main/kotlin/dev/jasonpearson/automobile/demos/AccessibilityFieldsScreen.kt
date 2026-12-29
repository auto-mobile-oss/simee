package dev.jasonpearson.automobile.demos

import android.content.Context
import android.os.Build
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.LinearLayout
import android.widget.TextView
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import dev.jasonpearson.automobile.design.system.components.AutoMobileTopAppBar
import dev.jasonpearson.automobile.sdk.TrackRecomposition

/**
 * Accessibility fields no other screen of this app sends: Compose test tags in a subtree without
 * `testTagsAsResourceId`, which a reader gets only by asking for them, and a View container with a
 * title (`AccessibilityNodeInfo.setContainerTitle`, API 34 and up).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AccessibilityFieldsScreen(onNavigateBack: () -> Unit) {
  TrackRecomposition(
    id = "screen.demo.a11y.fields",
    composableName = "AccessibilityFieldsScreen",
  ) {
    Scaffold(
      topBar = {
        AutoMobileTopAppBar(
          title = { Text(text = "Accessibility Fields") },
          navigationIcon = {
            IconButton(
              onClick = onNavigateBack,
              modifier = Modifier.semantics { testTag = "accessibility_fields_back" },
            ) {
              Icon(
                imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                contentDescription = "Back",
              )
            }
          },
        )
      },
    ) { paddingValues ->
      Column(
        modifier = Modifier.fillMaxSize().padding(paddingValues).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
      ) {
        TagsOutsideResourceIds()
        TitledContainer()
      }
    }
  }
}

@Composable
private fun TagsOutsideResourceIds() {
  var taps by rememberSaveable { mutableIntStateOf(0) }
  Column(
    // The app sets this to true at its root; the nearest value counts.
    modifier = Modifier.semantics { testTagsAsResourceId = false },
    verticalArrangement = Arrangement.spacedBy(8.dp),
  ) {
    Button(onClick = { taps += 1 }, modifier = Modifier.testTag("fields_tagged_button")) {
      Text(text = "Tagged button")
    }
    Text(text = "Taps: $taps", modifier = Modifier.testTag("fields_tagged_count"))
  }
}

@Composable
private fun TitledContainer() {
  val textColor = MaterialTheme.colorScheme.onSurface.toArgb()
  AndroidView(factory = ::titledContainer) { container ->
    for (i in 0 until container.childCount) {
      (container.getChildAt(i) as TextView).setTextColor(textColor)
    }
  }
}

private fun titledContainer(context: Context): LinearLayout =
  LinearLayout(context).apply {
    id = R.id.fields_titled_container
    orientation = LinearLayout.VERTICAL
    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
    accessibilityDelegate =
      object : View.AccessibilityDelegate() {
        override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
          super.onInitializeAccessibilityNodeInfo(host, info)
          if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            info.containerTitle = "Inbox"
          }
        }
      }
    for (label in listOf("First message", "Second message")) {
      addView(TextView(context).apply { text = label })
    }
  }
