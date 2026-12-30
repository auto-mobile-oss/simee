package dev.simee.bazel.testing

import java.util.BitSet
import org.objectweb.asm.AnnotationVisitor
import org.objectweb.asm.ClassReader
import org.objectweb.asm.ClassVisitor
import org.objectweb.asm.ClassWriter
import org.objectweb.asm.FieldVisitor
import org.objectweb.asm.Handle
import org.objectweb.asm.MethodVisitor
import org.objectweb.asm.Opcodes
import org.objectweb.asm.commons.AnnotationRemapper
import org.objectweb.asm.commons.ClassRemapper
import org.objectweb.asm.commons.FieldRemapper
import org.objectweb.asm.commons.MethodRemapper
import org.objectweb.asm.commons.Remapper

/**
 * Class files with the names a dex of an API level can't hold (a Kotlin test called `` `a, b` ``)
 * changed to ones it can: each character c a dex refuses becomes U+F000 + c, and host ART's runner
 * turns it back in what it reports (docs/host-test.md "Names a dex can't hold"). `Names` in
 * crates/emu-hostart/prepare/test-dex.py is the same for Gradle's classes and says more.
 */
class DexNames(api: Int) {
  private val refused =
    BitSet().apply {
      for (c in "!\"#%&'()*+,:<=>?@\\]^`{|}~") set(c.code)
      for (r in listOf(0..0x1F, 0x7F..0x9F, 0x200B..0x200F, 0x2028..0x202E, 0xFEFF..0xFEFF, 0xFFF0..0xFFFF)) set(r.first, r.last + 1)
      if (api < 30) for (r in listOf(0x20..0x20, 0xA0..0xA0, 0x1680..0x1680, 0x2000..0x200A, 0x202F..0x202F, 0x205F..0x205F, 0x3000..0x3000)) set(r.first, r.last + 1)
    }

  /** The name in the dex of a class (with its package), a member or a jar's entry. */
  fun name(name: String): String {
    if (name == "<init>" || name == "<clinit>" || name.none { refused[it.code] }) return name
    return buildString { for (c in name) if (refused[c.code]) appendCodePoint(BASE + c.code) else append(c) }
  }

  /** [text] with every changed name in it as it was. */
  fun original(text: String) = buildString {
    text.codePoints().forEach { appendCodePoint(if (it >= BASE && refused[it - BASE]) it - BASE else it) }
  }

  /** The class file [data], itself when it has no such name or can't be read (D8 then says why). */
  fun rewrite(data: ByteArray): ByteArray =
    try {
      val reader = ClassReader(data)
      val writer = ClassWriter(0)
      val names = Rewriter(writer, membersOf(reader))
      reader.accept(names, 0)
      if (names.changed) writer.toByteArray() else data
    } catch (_: RuntimeException) {
      data
    }

  /** The names of the fields and methods a class declares. */
  private fun membersOf(reader: ClassReader): Set<String> {
    val members = mutableSetOf<String>()
    reader.accept(
      object : ClassVisitor(Opcodes.ASM9) {
        override fun visitField(access: Int, name: String, descriptor: String, signature: String?, value: Any?): FieldVisitor? {
          members += name
          return null
        }

        override fun visitMethod(access: Int, name: String, descriptor: String, signature: String?, exceptions: Array<out String>?): MethodVisitor? {
          members += name
          return null
        }
      },
      ClassReader.SKIP_CODE,
    )
    return members
  }

  private inner class Rewriter(to: ClassVisitor, private val members: Set<String>) : ClassRemapper(Opcodes.ASM9, to, Changes()) {
    val changed
      get() = (remapper as Changes).seen

    override fun createAnnotationRemapper(descriptor: String?, to: AnnotationVisitor): AnnotationVisitor = Annotation(descriptor, to)

    override fun createFieldRemapper(to: FieldVisitor): FieldVisitor =
      object : FieldRemapper(Opcodes.ASM9, to, remapper) {
        override fun createAnnotationRemapper(descriptor: String?, to: AnnotationVisitor): AnnotationVisitor = Annotation(descriptor, to)
      }

    override fun createMethodRemapper(to: MethodVisitor): MethodVisitor =
      object : MethodRemapper(Opcodes.ASM9, to, remapper) {
        override fun createAnnotationRemapper(descriptor: String?, to: AnnotationVisitor): AnnotationVisitor = Annotation(descriptor, to)
      }

    /** With an enum constant's name, which ASM leaves, and the names in Kotlin's `@Metadata`. */
    private inner class Annotation(descriptor: String?, to: AnnotationVisitor) : AnnotationRemapper(Opcodes.ASM9, descriptor, to, remapper) {
      override fun visitEnum(name: String?, descriptor: String, value: String) =
        super.visitEnum(name, descriptor, remapper.mapFieldName(descriptor, value, descriptor))

      override fun visitArray(name: String?): AnnotationVisitor? {
        val array = super.visitArray(name)
        return if (descriptor == "Lkotlin/Metadata;" && name == "d2") MetadataNames(array) else array
      }

      override fun createAnnotationRemapper(descriptor: String?, to: AnnotationVisitor): AnnotationVisitor = Annotation(descriptor, to)
    }

    /**
     * The strings `@Metadata` takes names from: this class's members and descriptors. kotlin-reflect looks
     * each function it lists up by its name there, and JUnit 6 asks it about a class's `suspend` tests.
     */
    private inner class MetadataNames(to: AnnotationVisitor?) : AnnotationVisitor(Opcodes.ASM9, to) {
      override fun visit(name: String?, value: Any) {
        val text = value as? String
        super.visit(
          name,
          when {
            text == null -> value
            text in members -> remapper.mapMethodName("", text, "")
            DESCRIPTOR.matches(text) -> if (text[0] == '(') remapper.mapMethodDesc(text) else remapper.mapDesc(text)
            else -> value
          },
        )
      }
    }
  }

  /** What [name] makes of each kind of name in one class, and whether that changed any. */
  private inner class Changes : Remapper(Opcodes.ASM9) {
    var seen = false

    private fun changed(from: String) = name(from).also { if (it != from) seen = true }

    override fun map(internalName: String) = changed(internalName)

    override fun mapMethodName(owner: String, name: String, descriptor: String) = changed(name)

    override fun mapFieldName(owner: String, name: String, descriptor: String) = changed(name)

    override fun mapRecordComponentName(owner: String, name: String, descriptor: String) = changed(name)

    override fun mapInvokeDynamicMethodName(name: String, descriptor: String, bootstrap: Handle, vararg arguments: Any) = changed(name)

    override fun mapAnnotationAttributeName(descriptor: String?, name: String?) = name?.let(::changed)

    override fun mapInnerClassName(name: String, ownerName: String?, innerName: String?) = innerName?.let(::changed)
  }

  private companion object {
    const val BASE = 0xF000
    val DESCRIPTOR = Regex("""(\((\[*([BCDFIJSZ]|L[^;]+;))*\))?\[*([BCDFIJSZV]|L[^;]+;)""")
  }
}
