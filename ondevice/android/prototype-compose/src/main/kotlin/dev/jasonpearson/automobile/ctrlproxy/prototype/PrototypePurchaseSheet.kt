package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp

/**
 * The runtime's own sheet for `commerce.purchase` (#4094), in the prototype's window. It carries no
 * store's name, logo or layout and asks for no payment details, and says that nothing is charged.
 */
@Composable
internal fun PrototypePurchaseSheet(offer: PrototypePurchaseOffer) {
  Box(Modifier.fillMaxSize()) {
    Box(
      Modifier.fillMaxSize()
        .background(prototypeDialogScrimFallback(MaterialTheme.colorScheme))
        .clickable(remember { MutableInteractionSource() }, indication = null) { offer.cancel() }
        // Cancel is the accessible way out; the scrim would only repeat it.
        .clearAndSetSemantics {},
    )
    Surface(
      Modifier.align(Alignment.BottomCenter)
        .fillMaxWidth()
        // A tap beside the buttons must not reach the scrim.
        .clickable(remember { MutableInteractionSource() }, indication = null) {},
      shape = MaterialTheme.shapes.large,
    ) {
      Column(
        Modifier.padding(horizontal = 24.dp, vertical = 16.dp)
          .verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(8.dp),
      ) {
        Text(
          PROTOTYPE_PURCHASE_TITLE,
          Modifier.semantics { heading() },
          style = MaterialTheme.typography.titleLarge,
        )
        Surface(
          Modifier.fillMaxWidth(),
          shape = MaterialTheme.shapes.small,
          color = MaterialTheme.colorScheme.secondaryContainer,
        ) {
          Text(PROTOTYPE_PURCHASE_BANNER, Modifier.padding(horizontal = 12.dp, vertical = 8.dp))
        }
        Text(offer.item.title, style = MaterialTheme.typography.bodyLarge)
        Text(
          offer.item.terms,
          style = MaterialTheme.typography.bodyMedium,
          color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Row(
          Modifier.fillMaxWidth(),
          horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
        ) {
          TextButton(
            onClick = offer::cancel,
            Modifier.semantics { testTag = "$PROTOTYPE_PURCHASE_SHEET/cancel" },
          ) {
            Text("Cancel")
          }
          Button(
            onClick = offer::confirm,
            Modifier.semantics { testTag = "$PROTOTYPE_PURCHASE_SHEET/confirm" },
          ) {
            Text("Confirm")
          }
        }
      }
    }
  }
}

internal const val PROTOTYPE_PURCHASE_TITLE = "Simulated purchase"

internal const val PROTOTYPE_PURCHASE_BANNER = "No real charge"

/** No spec can use this id: node ids don't start with two underscores. */
internal const val PROTOTYPE_PURCHASE_SHEET = "__purchaseSheet"
