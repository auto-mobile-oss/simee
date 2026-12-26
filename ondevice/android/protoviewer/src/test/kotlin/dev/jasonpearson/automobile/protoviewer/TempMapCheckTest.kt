package dev.jasonpearson.automobile.protoviewer

import dev.jasonpearson.automobile.protocol.PrototypeBundleReadResult
import dev.jasonpearson.automobile.protocol.PrototypeBundleReader
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Test

class TempMapCheckTest {
  @Test
  fun deviceCheckBundleIsAccepted() {
    val file =
      File(
        "/private/tmp/claude-501/s/919800537716/scratchpad/mapnode/check/map-check.automobile-proto",
      )
    val read = PrototypeBundleReader.read(file.readBytes())
    assertEquals("$read", true, read is PrototypeBundleReadResult.Success)
    val spec = (read as PrototypeBundleReadResult.Success).bundle.spec
    val result =
      PrototypeSpecValidator.validate(
        spec,
        protoViewerMcpAbout(42, "test").capabilities,
        library = true,
      )
    assertEquals(null, (result as? PrototypeSpecValidation.Failure)?.error)
  }
}
