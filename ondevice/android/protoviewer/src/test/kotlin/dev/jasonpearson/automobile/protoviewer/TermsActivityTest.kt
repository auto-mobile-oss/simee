package dev.jasonpearson.automobile.protoviewer

import android.content.Intent
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

@RunWith(RobolectricTestRunner::class)
class TermsActivityTest {
  @get:Rule val compose = createComposeRule()

  @Test
  fun parsesTheMarkdownTheTermsUse() {
    assertEquals(
      listOf(
        TermsBlock(TermsStyle.Title, "Terms"),
        TermsBlock(TermsStyle.Paragraph, "First line second line."),
        TermsBlock(TermsStyle.Heading, "Rules"),
        TermsBlock(TermsStyle.Bullet, "one that wraps;"),
        TermsBlock(
          TermsStyle.Bullet,
          "choose Report to email a@example.com now.",
          listOf(TermsLink("a@example.com", "mailto:a@example.com")),
        ),
        TermsBlock(
          TermsStyle.Paragraph,
          "See the privacy policy.",
          listOf(TermsLink("privacy policy", TERMS_LINK_BASE + "privacy.md")),
        ),
      ),
      parseTerms(
        """
        # Terms

        First line
        second line.

        ## Rules

        - one that
          wraps;
        - choose **Report** to email
          [a@example.com](mailto:a@example.com) now.

        See the [privacy policy](privacy.md).
        """,
      ),
    )
  }

  @Test
  fun showsTheBundledTermsAndOpensTheirLinks() {
    val controller = Robolectric.buildActivity(TermsActivity::class.java).setup()
    val activity = controller.get()
    val terms =
      parseTerms(
        activity.resources.openRawResource(R.raw.terms_of_use).bufferedReader().use {
          it.readText()
        },
      )
    // No Markdown is left in what a person reads.
    assertTrue(terms.none { block -> "**" in block.text || "](" in block.text })
    assertEquals(TermsStyle.Title, terms.first().style)
    compose.onNodeWithText("ProtoViewer terms of use").assertExists()

    compose.onNodeWithText(REPORT_CONTACT_EMAIL).performScrollTo().performClick()
    assertEquals(Intent.ACTION_SENDTO, shadowOf(activity).nextStartedActivity.action)
    compose.onNodeWithText("privacy policy").performScrollTo().performClick()
    val page = shadowOf(activity).nextStartedActivity
    assertEquals(Intent.ACTION_VIEW, page.action)
    assertEquals(TERMS_LINK_BASE + "privacy.md", page.dataString)
    controller.pause().stop().destroy()
  }
}
