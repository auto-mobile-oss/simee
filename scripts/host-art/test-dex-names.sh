#!/usr/bin/env bash
# needs: javac python3
# test-dex.py's `Names` (#4694): class files javac made, given names a dex can't hold, still run on a JVM
# once those are changed, with every string as it was. HostArtDexerTest.kt checks Bazel's twin, DexNames.kt.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# macOS has a javac on the PATH with no JDK behind it.
if ! javac -version >/dev/null 2>&1 && [ "${SCRIPT_TESTS_STRICT:-0}" != 1 ]; then
  echo "skipped: no JDK"
  exit 0
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/test-dex-names.XXXXXX")
trap 'rm -rf "$work"' EXIT

# In the class files each qCq becomes `, '` and each qPq `(x)`, in names and strings alike: javac takes no
# such name, and an equal constant is one entry for both. A class gets no space, which the JVM's
# parser of generic signatures refuses.
cat >"$work/Odd.java" <<'J'
import java.lang.annotation.*;
import java.lang.reflect.*;
import java.util.*;
import java.util.function.*;

public class Odd {
  enum Kind { oneqCqtwo, plain }

  @Retention(RetentionPolicy.RUNTIME)
  @Target({ElementType.TYPE_USE, ElementType.METHOD, ElementType.PARAMETER, ElementType.TYPE})
  @interface Of {
    String text();
    Class<?> type() default InqPqner.class;
    String[] more() default {"oneqCqtwo"};
    int oddqCqelement() default 3;
  }

  @Retention(RetentionPolicy.RUNTIME)
  @interface Which { Kind value(); }

  static class InqPqner<T> {
    class DeqPqep { T t; }
  }

  record Pair(@Of(text = "leftqCqright") InqPqner<String> leftqCqright, List<InqPqner<String>.DeqPqep[]> deep) {}

  long fieldqCqone = 5L;

  @Which(Kind.oneqCqtwo)
  @Of(text = "callqCqme", more = {"callqCqme"}, oddqCqelement = 4)
  <T extends InqPqner<T>> String callqCqme(@Of(text = "p") T a, Map<? super InqPqner<?>, T[]> b) {
    class LocqPqal {
      @Override public String toString() { return "callqCqme"; }
    }
    @Of(text = "local") InqPqner<String> made = new InqPqner<>();
    Supplier<Object> make = LocqPqal::new;
    Function<InqPqner<String>, Object> lambda = x -> x == made ? make.get() : null;
    for (InqPqner<?>[] none : new InqPqner<?>[0][0]) throw new AssertionError(none);
    switch (Kind.valueOf("oneqCqtwo")) {
      case oneqCqtwo: return lambda.apply(made) + " " + fieldqCqone;
      default: return "";
    }
  }

  static String coded(String s) {
    StringBuilder b = new StringBuilder();
    for (char c : s.toCharArray()) b.append(",'()".indexOf(c) < 0 ? c : (char) (0xF000 + c));
    return b.toString();
  }

  static void same(Object got, Object want) {
    if (!Objects.equals(got, want)) throw new AssertionError("got " + got + ", not " + want);
  }

  public static void main(String[] args) throws Exception {
    same(new Odd().callqCqme(null, null), "callqCqme 5");
    Method m = Arrays.stream(Odd.class.getDeclaredMethods()).filter(x -> x.isAnnotationPresent(Of.class)).findFirst().get();
    same(m.getName(), coded("callqCqme"));
    Of of = m.getAnnotation(Of.class);
    same(of.text() + of.more()[0] + of.oddqCqelement(), "callqCqmecallqCqme4");
    same(of.type(), InqPqner.class);
    // The JVM looks an enum constant up by Enum.name(), a string; ART by the field, whose name this is.
    try {
      same(m.getAnnotation(Which.class).value(), null);
    } catch (EnumConstantNotPresentException e) {
      same(e.constantName(), coded("oneqCqtwo"));
    }
    same(Kind.oneqCqtwo.name(), "oneqCqtwo");
    String inner = "Odd$" + coded("InqPqner");
    same(InqPqner.class.getName(), inner);
    same(InqPqner.class.getSimpleName(), coded("InqPqner"));
    same(m.toGenericString().contains("<T extends " + inner + "<T>>"), true);
    same(m.getGenericParameterTypes()[1].getTypeName(), "java.util.Map<? super " + inner + "<?>, T[]>");
    same(((Of) m.getParameterAnnotations()[0][0]).text(), "p");
    RecordComponent[] parts = Pair.class.getRecordComponents();
    same(parts[0].getName(), coded("leftqCqright"));
    same(parts[0].getAnnotatedType().getAnnotation(Of.class).text(), "leftqCqright");
    same(parts[1].getGenericType().getTypeName(), "java.util.List<" + inner + "<java.lang.String>$" + coded("DeqPqep") + "[]>");
    same(InqPqner.class.getNestHost(), Odd.class);
    same(new Pair(null, null).leftqCqright(), null);
    System.out.println("ran");
  }
}
J
javac --release 17 -g -d "$work/javac" "$work/Odd.java"

PYTHONDONTWRITEBYTECODE=1 python3 -I - "$here/../../crates/emu-hostart/prepare/test-dex.py" "$work" <<'P'
import importlib.util, pathlib, sys

spec = importlib.util.spec_from_file_location("test_dex", sys.argv[1])
td = importlib.util.module_from_spec(spec)
spec.loader.exec_module(td)
work = pathlib.Path(sys.argv[2])
names = td.Names(35)


def same(got, want):
    assert got == want, f"got {got!r}, not {want!r}"


for name in ["a, b", "it's (x) #1", "\U0001f469\u200d\U0001f4bb", "\ufeff\uffff\x00"]:
    changed = names.name(name)
    assert not names.any.search(changed), name
    same(names.original(changed), name)
same(names.name("a, b"), "a\uf02c b")
same(td.Names(29).name("a, b"), "a\uf02c\uf020b")
same(names.name("<init>"), "<init>")
same(names.fixed("name", b"a\xc0\x80,\xed\xa0\xbd\xe2\x80\x8d"), b"a\xef\x80\x80\xef\x80\xac\xed\xa0\xbd\xed\xa0\x84\xed\xb0\x8d")

for kind, text, want in [
    ("descriptor", "(I[La/B(;JLc/D;)V", "(I[La/B\uf028;JLc/D;)V"),
    ("signature", "<T:Ljava/lang/Object;L::La/B,<TT;>;:Lc/D;>La/E'<-TT;*+[I>.F#<La/G!;>.H;La/I;", "<T:Ljava/lang/Object;L::La/B\uf02c<TT;>;:Lc/D;>La/E\uf027<-TT;*+[I>.F\uf023<La/G\uf021;>.H;La/I;"),
    ("signature", "<T:Ljava/lang/Exception;>(TT;[[ILa/B,;)TT;^TT;^La/C,;", "<T:Ljava/lang/Exception;>(TT;[[ILa/B\uf02c;)TT;^TT;^La/C\uf02c;"),
    ("signature", "()V", "()V"),
]:
    same(names.fixed(kind, text.encode()).decode(), want)

out = work / "out"
out.mkdir()
changed = 0
for f in sorted((work / "javac").iterdir()):
    plain = f.read_bytes()
    assert names.rewrite(plain) is plain, f"{f.name} has nothing to change"
    odd = plain.replace(b"qCq", b", '").replace(b"qPq", b"(x)")
    new = names.rewrite(odd)
    changed += new is not odd
    entry = f.name.replace("qPq", "(x)")
    (out / names.name(entry)).write_bytes(new)
    for cut in range(0, len(odd), 7):
        names.rewrite(odd[:cut])  # a torn class is no error here: D8 refuses it
assert changed >= 5, changed
P

got=$(java -Dfile.encoding=UTF-8 -Dsun.jnu.encoding=UTF-8 -cp "$work/out" Odd)
[ "$got" = ran ] || {
  echo "FAIL the changed classes: $got" >&2
  exit 1
}
echo "ok"
