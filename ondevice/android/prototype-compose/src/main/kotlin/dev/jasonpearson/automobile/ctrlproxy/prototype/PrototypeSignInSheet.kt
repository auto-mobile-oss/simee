package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp

/**
 * The runtime's own account chooser for `auth.signIn` (#4094), in the prototype's window. It
 * carries no provider's name, logo or button, and says that the sign-in is simulated.
 */
@Composable
internal fun PrototypeSignInSheet(chooser: PrototypeSignInChooser) {
  Box(Modifier.fillMaxSize()) {
    Box(
      Modifier.fillMaxSize()
        .background(prototypeDialogScrimFallback(MaterialTheme.colorScheme))
        .clickable(remember { MutableInteractionSource() }, indication = null) { chooser.cancel() }
        // Cancel is the accessible way out; the scrim would only repeat it.
        .clearAndSetSemantics {},
    )
    Surface(
      Modifier.align(Alignment.BottomCenter)
        .fillMaxWidth()
        // A tap between the rows must not reach the scrim.
        .clickable(remember { MutableInteractionSource() }, indication = null) {},
      shape = MaterialTheme.shapes.large,
    ) {
      Column(Modifier.padding(vertical = 16.dp).verticalScroll(rememberScrollState())) {
        Text(
          PROTOTYPE_SIGN_IN_TITLE,
          Modifier.padding(horizontal = 24.dp, vertical = 8.dp).semantics { heading() },
          style = MaterialTheme.typography.titleLarge,
        )
        chooser.accounts.forEach { account ->
          Column(
            Modifier.fillMaxWidth()
              .heightIn(min = 56.dp)
              .clickable(role = Role.Button) { chooser.choose(account.id) }
              .semantics { testTag = "$PROTOTYPE_SIGN_IN_SHEET/account/${account.id}" }
              .padding(horizontal = 24.dp, vertical = 8.dp),
          ) {
            Text(account.name, style = MaterialTheme.typography.bodyLarge)
            Text(
              account.email,
              style = MaterialTheme.typography.bodyMedium,
              color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
          }
        }
        TextButton(
          onClick = chooser::cancel,
          Modifier.align(Alignment.End).padding(horizontal = 16.dp).semantics {
            testTag = "$PROTOTYPE_SIGN_IN_SHEET/cancel"
          },
        ) {
          Text("Cancel")
        }
      }
    }
  }
}

internal const val PROTOTYPE_SIGN_IN_TITLE = "Simulated sign-in"

/** No spec can use this id: node ids don't start with two underscores. */
internal const val PROTOTYPE_SIGN_IN_SHEET = "__signInSheet"
