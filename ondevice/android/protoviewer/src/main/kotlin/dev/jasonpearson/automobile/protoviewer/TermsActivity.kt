package dev.jasonpearson.automobile.protoviewer

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

/** The terms of use, bundled so they can be read offline before accepting them (#4065). */
class TermsActivity : ComponentActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val terms =
      parseTerms(
        resources.openRawResource(R.raw.terms_of_use).bufferedReader().use { it.readText() },
      )
    setContent { ProtoViewerTheme { TermsScreen(terms, ::openLink) } }
  }

  private fun openLink(url: String) {
    if (url.startsWith("mailto:")) launchReport(this, getString(R.string.contact_subject), "")
    else launchWebPage(this, url)
  }
}

@Composable
internal fun TermsScreen(terms: List<TermsBlock>, openLink: (String) -> Unit) {
  Column(
    Modifier.fillMaxSize()
      .windowInsetsPadding(WindowInsets.safeDrawing)
      .verticalScroll(rememberScrollState())
      .padding(16.dp),
    verticalArrangement = Arrangement.spacedBy(8.dp),
  ) {
    for (block in terms) {
      TermsText(block)
      // Each link is its own button under its text, a full-size touch target with a name.
      for (link in block.links) {
        TextButton(onClick = { openLink(link.url) }) { Text(link.label) }
      }
    }
  }
}

@Composable
private fun TermsText(block: TermsBlock) {
  val typography = MaterialTheme.typography
  when (block.style) {
    TermsStyle.Title ->
      Text(block.text, Modifier.semantics { heading() }, style = typography.headlineSmall)
    TermsStyle.Heading ->
      Text(block.text, Modifier.semantics { heading() }, style = typography.titleMedium)
    TermsStyle.Bullet -> Text(stringResource(R.string.terms_bullet, block.text))
    TermsStyle.Paragraph -> Text(block.text)
  }
}

/** Asks for the terms of use once, before the first share (#4065). */
@Composable
internal fun TermsDialog(read: () -> Unit, accept: () -> Unit, cancel: () -> Unit) {
  AlertDialog(
    onDismissRequest = cancel,
    title = { Text(stringResource(R.string.terms_title)) },
    text = {
      Column(Modifier.verticalScroll(rememberScrollState())) {
        Text(stringResource(R.string.terms_body))
        TextButton(modifier = Modifier.testTag("read-terms"), onClick = read) {
          Text(stringResource(R.string.terms_read))
        }
      }
    },
    confirmButton = {
      TextButton(modifier = Modifier.testTag("accept-terms"), onClick = accept) {
        Text(stringResource(R.string.terms_accept))
      }
    },
    dismissButton = { TextButton(onClick = cancel) { Text(stringResource(R.string.cancel)) } },
  )
}
