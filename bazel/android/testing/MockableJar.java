package dev.simee.bazel.testing;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.Enumeration;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.jar.JarOutputStream;
import org.objectweb.asm.ClassReader;
import org.objectweb.asm.ClassWriter;
import org.objectweb.asm.Opcodes;
import org.objectweb.asm.Type;
import org.objectweb.asm.tree.AbstractInsnNode;
import org.objectweb.asm.tree.ClassNode;
import org.objectweb.asm.tree.InsnList;
import org.objectweb.asm.tree.InsnNode;
import org.objectweb.asm.tree.LdcInsnNode;
import org.objectweb.asm.tree.MethodInsnNode;
import org.objectweb.asm.tree.MethodNode;
import org.objectweb.asm.tree.TypeInsnNode;

/**
 * The android.jar a module's plain JVM unit tests run against, as the Android Gradle plugin makes
 * it: every method of the SDK's stub jar, which throws "Stub!", either throws "not mocked" or, with
 * --return-default-values (testOptions.unitTests.isReturnDefaultValues), returns 0, false or
 * null; constructors only call their superclass's; and nothing is final, so mocking libraries can
 * subclass it.
 *
 * <pre>MockableJar [--return-default-values] android.jar out.jar</pre>
 */
public final class MockableJar {
  private MockableJar() {}

  public static void main(String[] args) throws IOException {
    int i = 0;
    boolean defaults = false;
    if (args.length == 3 && args[0].equals("--return-default-values")) {
      defaults = true;
      i = 1;
    } else if (args.length != 2) {
      System.err.println("usage: MockableJar [--return-default-values] android.jar out.jar");
      System.exit(2);
    }
    try (JarFile in = new JarFile(args[i]);
        OutputStream file = Files.newOutputStream(Paths.get(args[i + 1]));
        JarOutputStream out = new JarOutputStream(file)) {
      for (Enumeration<JarEntry> e = in.entries(); e.hasMoreElements(); ) {
        JarEntry entry = e.nextElement();
        if (entry.isDirectory()) continue;
        byte[] bytes;
        try (InputStream s = in.getInputStream(entry)) {
          bytes = s.readAllBytes();
        }
        if (entry.getName().endsWith(".class")) bytes = rewrite(bytes, defaults);
        JarEntry copy = new JarEntry(entry.getName());
        copy.setTime(0);
        out.putNextEntry(copy);
        out.write(bytes);
        out.closeEntry();
      }
    }
  }

  private static byte[] rewrite(byte[] bytes, boolean defaults) {
    ClassNode node = new ClassNode(Opcodes.ASM9);
    new ClassReader(bytes).accept(node, 0);
    node.access &= ~Opcodes.ACC_FINAL;
    for (MethodNode method : node.methods) {
      method.access &= ~Opcodes.ACC_FINAL;
      if ((method.access & Opcodes.ACC_ABSTRACT) != 0) continue;
      method.access &= ~Opcodes.ACC_NATIVE;
      method.tryCatchBlocks.clear();
      if (method.localVariables != null) method.localVariables.clear();
      InsnList code = method.instructions;
      if (method.name.equals("<init>")) {
        // Keep the call to the superclass's constructor; drop the throw after it.
        boolean dead = false;
        for (AbstractInsnNode insn : code.toArray()) {
          if (dead) {
            code.remove(insn);
          } else if (insn.getOpcode() == Opcodes.INVOKESPECIAL) {
            code.insert(insn, new InsnNode(Opcodes.RETURN));
            dead = true;
          }
        }
      } else {
        code.clear();
        if (defaults || method.name.equals("<clinit>")) {
          returnDefault(code, Type.getReturnType(method.desc));
        } else {
          code.add(new TypeInsnNode(Opcodes.NEW, "java/lang/RuntimeException"));
          code.add(new InsnNode(Opcodes.DUP));
          code.add(
              new LdcInsnNode(
                  "Method "
                      + method.name
                      + " in "
                      + node.name
                      + " not mocked. See https://developer.android.com/r/studio-ui/build/not-mocked"));
          code.add(
              new MethodInsnNode(
                  Opcodes.INVOKESPECIAL,
                  "java/lang/RuntimeException",
                  "<init>",
                  "(Ljava/lang/String;)V",
                  false));
          code.add(new InsnNode(Opcodes.ATHROW));
        }
      }
    }
    ClassWriter writer = new ClassWriter(ClassWriter.COMPUTE_MAXS);
    node.accept(writer);
    return writer.toByteArray();
  }

  private static void returnDefault(InsnList code, Type type) {
    switch (type.getSort()) {
      case Type.VOID:
        code.add(new InsnNode(Opcodes.RETURN));
        break;
      case Type.BOOLEAN:
      case Type.CHAR:
      case Type.BYTE:
      case Type.SHORT:
      case Type.INT:
        code.add(new InsnNode(Opcodes.ICONST_0));
        code.add(new InsnNode(Opcodes.IRETURN));
        break;
      case Type.LONG:
        code.add(new InsnNode(Opcodes.LCONST_0));
        code.add(new InsnNode(Opcodes.LRETURN));
        break;
      case Type.FLOAT:
        code.add(new InsnNode(Opcodes.FCONST_0));
        code.add(new InsnNode(Opcodes.FRETURN));
        break;
      case Type.DOUBLE:
        code.add(new InsnNode(Opcodes.DCONST_0));
        code.add(new InsnNode(Opcodes.DRETURN));
        break;
      default:
        code.add(new InsnNode(Opcodes.ACONST_NULL));
        code.add(new InsnNode(Opcodes.ARETURN));
    }
  }
}
