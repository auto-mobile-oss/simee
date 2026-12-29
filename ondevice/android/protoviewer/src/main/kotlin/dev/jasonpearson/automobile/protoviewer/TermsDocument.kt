package dev.jasonpearson.automobile.protoviewer

import android.content.res.Resources

internal enum class TermsStyle {
  Title,
  Heading,
  Bullet,
  Paragraph,
}

internal data class TermsLink(val label: String, val url: String)

/** One block of the terms as plain text, with the links it names. */
internal data class TermsBlock(
  val style: TermsStyle,
  val text: String,
  val links: List<TermsLink> = emptyList(),
)

/** Where the terms' relative links (`privacy.md`, `support.md`) are published. */
internal const val TERMS_LINK_BASE =
  "https://github.com/auto-mobile-oss/simee/blob/main/docs/protoviewer/"

private val markdownLink = Regex("""\[([^\]]+)]\(([^)]+)\)""")

/** The bundled terms, with [REPORT_CONTACT_EMAIL] in place of `{contact}`. */
internal fun bundledTerms(resources: Resources): List<TermsBlock> =
  parseTerms(
    resources
      .openRawResource(R.raw.terms_of_use)
      .bufferedReader()
      .use { it.readText() }
      .replace("{contact}", REPORT_CONTACT_EMAIL),
  )

/** Reads the Markdown the bundled terms use: headings, bullets, paragraphs, bold and links. */
internal fun parseTerms(markdown: String): List<TermsBlock> {
  val blocks = mutableListOf<TermsBlock>()
  var style = TermsStyle.Paragraph
  val lines = mutableListOf<String>()
  fun flush() {
    if (lines.isNotEmpty()) blocks += termsBlock(style, lines.joinToString(" "))
    lines.clear()
    style = TermsStyle.Paragraph
  }
  for (line in markdown.lineSequence().map(String::trim)) {
    when {
      line.isEmpty() -> flush()
      line.startsWith("# ") -> {
        flush()
        blocks += termsBlock(TermsStyle.Title, line.drop(2))
      }
      line.startsWith("## ") -> {
        flush()
        blocks += termsBlock(TermsStyle.Heading, line.drop(3))
      }
      line.startsWith("- ") -> {
        flush()
        style = TermsStyle.Bullet
        lines += line.drop(2)
      }
      else -> lines += line
    }
  }
  flush()
  return blocks
}

private fun termsBlock(style: TermsStyle, markdown: String): TermsBlock =
  TermsBlock(
    style,
    markdown.replace(markdownLink) { it.groupValues[1] }.replace("**", ""),
    markdownLink
      .findAll(markdown)
      .map { match ->
        val (label, target) = match.destructured
        TermsLink(label, if (':' in target) target else TERMS_LINK_BASE + target)
      }
      .toList(),
  )
