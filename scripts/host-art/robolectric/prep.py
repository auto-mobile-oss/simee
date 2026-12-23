"""Throwaway: turns a Gradle module's Robolectric unit tests into dex that plain host ART runs.

  prep.py CP_DIR OUT D8_JAR ANDROID_JAR FW_CACHE

CP_DIR comes from cp.gradle (cp.txt, tests.txt, deps.txt). OUT gets boot.jar (what ART's libcore
lacks), shadow.jar (the Robolectric classes replaced), tests.jar, libs.jar, res/ (every resource)
and robolectric-deps.properties naming the SDK jars, whose classes are dexed into FW_CACHE."""
import glob, hashlib, os, re, shutil, struct, subprocess, sys, time, zipfile, zlib

cpdir, out, d8, android, fw = [os.path.abspath(a) for a in sys.argv[1:6]]
here = os.path.dirname(os.path.abspath(__file__))
os.makedirs(out, exist_ok=True)
os.makedirs(fw, exist_ok=True)
SIZE = {3: 4, 4: 4, 5: 8, 6: 8, 7: 2, 8: 2, 9: 4, 10: 4, 11: 4, 12: 4, 15: 3, 16: 2, 17: 4, 18: 4, 19: 2, 20: 2}


def patch(b, lone):
    """Constant pool edits: broken records made plain, annotations D8 or ART would trip on renamed away."""
    rec, mock, crit = b"java/lang/Record" in b, b"annotations/DoNotMock;" in b, b"annotation/optimization/" in b
    ver = b"java/lang/Runtime$Version" in b  # Runtime.version(), which Android 15 lacks: simee.Rt answers 21
    if not (rec or mock or crit or lone or ver):
        return b
    n, p, i, o = struct.unpack_from(">H", b, 8)[0], 10, 1, bytearray(b[:10])
    while i < n:
        t = b[p]
        if t == 1:
            l = struct.unpack_from(">H", b, p + 1)[0]
            s = b[p + 3:p + 3 + l]
            if s == b"java/lang/Record" and lone is not None:
                s = b"java/lang/Object"
            elif s == b"Record" and rec and lone is not None:
                s = b"Recorx"
            elif mock and lone is not None and s in (b"RuntimeInvisibleAnnotations", b"RuntimeVisibleAnnotations"):
                s = s[:-1] + b"x"
            elif lone and s in (b"NestHost", b"NestMembers"):
                s = s[:-1] + b"x"
            elif s in (b"Ldalvik/annotation/optimization/CriticalNative;", b"Ldalvik/annotation/optimization/FastNative;"):
                s = s[:-2] + b"x;"  # Robolectric's library registers these natives as plain JNI
            elif ver and b"java/lang/Runtime" in s:
                s = s.replace(b"java/lang/Runtime", b"simee/Rt")
            o += b"\x01" + struct.pack(">H", len(s)) + s
            p += 3 + l
        else:
            o += b[p:p + 1 + SIZE[t]]
            p += 1 + SIZE[t]
            if t in (5, 6):
                i += 1
        i += 1
    return bytes(o) + b[p:]


ODD = {c: chr(0x3100 + c) for c in range(33, 127) if chr(c) not in "$-_/" and not chr(c).isalnum()}


def dexable(classes):
    """Kotlin names with a comma or a quote, which dex can't hold: each becomes U+31xx everywhere the name is used."""
    odd = lambda x: x.decode("utf8", "surrogatepass").translate(ODD).encode("utf8", "surrogatepass")
    pools, bad = {}, set()
    for n, b in classes.items():
        k, p, i, pool, at = struct.unpack_from(">H", b, 8)[0], 10, 1, {}, []
        while i < k:
            t = b[p]
            if t == 1:
                l = struct.unpack_from(">H", b, p + 1)[0]
                pool[i] = b[p + 3:p + 3 + l]
                p += 3 + l
            else:
                p += 1 + SIZE[t]
                i += t in (5, 6)
            i += 1
        pools[n] = p
        if n[:-6].translate(ODD) != n[:-6]:
            bad.add(n[:-6].encode())
        p += 6
        p += 2 + 2 * struct.unpack_from(">H", b, p)[0]
        for _ in range(2):
            c = struct.unpack_from(">H", b, p)[0]
            p += 2
            for _ in range(c):
                name = pool[struct.unpack_from(">H", b, p + 2)[0]]
                if name not in (b"<init>", b"<clinit>") and odd(name) != name:
                    bad.add(name)
                a = struct.unpack_from(">H", b, p + 6)[0]
                p += 8
                for _ in range(a):
                    p += 6 + struct.unpack_from(">I", b, p + 2)[0]
    if not bad:
        return classes
    done = {}
    for n, b in classes.items():
        k, p, i, o = struct.unpack_from(">H", b, 8)[0], 10, 1, bytearray(b[:10])
        while i < k:
            t = b[p]
            if t == 1:
                l = struct.unpack_from(">H", b, p + 1)[0]
                s = b[p + 3:p + 3 + l]
                for x in bad:
                    if s == x or b"/" in x and x in s:
                        s = s.replace(x, odd(x))
                o += b"\x01" + struct.pack(">H", len(s)) + s
                p += 3 + l
            else:
                o += b[p:p + 1 + SIZE[t]]
                p += 1 + SIZE[t]
                i += t in (5, 6)
            i += 1
        done[n[:-6].translate(ODD) + ".class"] = bytes(o) + b[p:]
    return done


def run_d8(src, dst, *more, api="35"):
    cmd = ["java", "-Xmx6g", "-cp", d8, "com.android.tools.r8.D8", "--release", "--min-api", api, "--output", dst, *more, src]
    return subprocess.run(cmd, capture_output=True, text=True)


def sdk_hide(b):
    """D8 takes SDK_INT to be at least --min-api and drops the checks; under another name of the same length and place in the order it can't."""
    return b.replace(b"\x01\x00\x07SDK_INT", b"\x01\x00\x07SDK_INS").replace(b"\x01\x00\x0cSDK_INT_FULL", b"\x01\x00\x0cSDK_INS_FULL")


def sdk_show(jar):
    """SDK_INT's name back in every dex of jar, with the checksums made right."""
    z = zipfile.ZipFile(jar)
    with zipfile.ZipFile(jar + ".part", "w") as o:
        for n in z.namelist():
            b = z.read(n)
            if n.endswith(".dex"):
                assert b"\x07SDK_INT\0" not in b
                b = bytearray(b.replace(b"\x07SDK_INS\0", b"\x07SDK_INT\0").replace(b"\x0cSDK_INS_FULL\0", b"\x0cSDK_INT_FULL\0"))
                b[12:32] = hashlib.sha1(b[32:]).digest()
                b[8:12] = struct.pack("<I", zlib.adler32(b[12:]))
            store(o, n, bytes(b))
    os.rename(jar + ".part", jar)


def store(o, name, data):
    """A stored entry aligned to 4 bytes, so ART maps the dex instead of unpacking it."""
    zi = zipfile.ZipInfo(name)
    pad = -(o.fp.tell() + 30 + len(name)) % 4
    zi.extra = b"\0" * pad
    o.writestr(zi, data)


FD = b"\0java/io/FileDescriptor\0", b"\0java/io/FileDescriptox\0"  # see boot/java/io/FileDescriptox.java


def framework(src):
    dst = os.path.join(fw, os.path.basename(src))
    if os.path.exists(dst):
        z = zipfile.ZipFile(dst)  # an SDK 35 jar carries its own native library
        if any(n.endswith(".so") and FD[0] in z.read(n) for n in z.namelist()):
            with zipfile.ZipFile(dst + ".part", "w") as o:
                for i in z.infolist():
                    b = z.read(i)
                    if i.filename.endswith(".dex"):
                        store(o, i.filename, b)
                    else:
                        o.writestr(zipfile.ZipInfo(i.filename), b.replace(*FD) if i.filename.endswith(".so") else b, compress_type=i.compress_type)
            os.rename(dst + ".part", dst)
        return dst, 0
    t, z, tmp = time.time(), zipfile.ZipFile(src), dst + ".in.jar"
    names = set(z.namelist())
    with zipfile.ZipFile(tmp, "w") as o:
        for n in z.namelist():
            if n.endswith(".class") and not n.startswith(("META-INF/", "java/", "com/android/internal/net/ipsec/")):
                o.writestr(n, patch(z.read(n), "$" in n and n.split("$")[0] + ".class" not in names))
    r = run_d8(tmp, dst + ".dex.jar")
    if r.returncode:
        sys.exit("framework d8 failed: " + src + "\n" + "\n".join(l[:300] for l in r.stderr.splitlines() if not l.startswith("Warning"))[:4000])
    with zipfile.ZipFile(dst + ".part", "w") as o:
        d = zipfile.ZipFile(dst + ".dex.jar")
        for n in d.namelist():
            store(o, n, d.read(n))
        for i in z.infolist():
            if not i.filename.endswith((".class", "/")):
                o.writestr(zipfile.ZipInfo(i.filename), z.read(i), compress_type=i.compress_type)
    os.remove(tmp)
    os.remove(dst + ".dex.jar")
    os.rename(dst + ".part", dst)
    return framework(src)[0], time.time() - t


def entries(p):
    if os.path.isdir(p):
        for d, _, fs in os.walk(p):
            for f in fs:
                q = os.path.join(d, f)
                yield os.path.relpath(q, p), (lambda q=q: open(q, "rb").read())
    elif zipfile.is_zipfile(p):
        z = zipfile.ZipFile(p)
        for n in z.namelist():
            if not n.endswith("/"):
                yield n, (lambda n=n: z.read(n))


def dex(classes, name, *more, **kw):
    """Dexes {entry: bytes} into OUT/name; a class D8 refuses is dropped and named."""
    dropped = []
    while True:
        src = os.path.join(out, name + ".in.jar")
        with zipfile.ZipFile(src, "w") as o:
            for n, b in classes.items():
                o.writestr(n, b if name in ("boot.jar", "stubs.jar") else sdk_hide(b))
        r = run_d8(src, os.path.join(out, name), *more, **kw)
        if r.returncode == 0:
            if name not in ("boot.jar", "stubs.jar"):
                sdk_show(os.path.join(out, name))
            if name != "tests.jar":
                os.remove(src)
            return dropped
        bad = set(re.findall(r"\.jar:(\S.*?\.class)", "\n".join(l for l in r.stderr.splitlines() if l.startswith("Error"))))
        if not bad:
            sys.exit(f"d8 {name} failed:\n" + r.stderr[:3000])
        for b in bad:
            classes.pop(b, None)
            dropped.append(b)
            print("left out", b, [l[:200] for l in r.stderr.splitlines() if b in l][:1])


def lines(f):
    return [l.strip() for l in open(os.path.join(cpdir, f)) if l.strip()]


def javac(srcs, dst, *args):
    shutil.rmtree(dst, ignore_errors=True)
    os.makedirs(dst)
    subprocess.run(["javac", "-nowarn", "-Xlint:none", "-proc:none", "-d", dst, *args, *srcs], check=True)
    return {n: f() for n, f in entries(dst)}


def sources(d):
    return glob.glob(os.path.join(here, d, "**", "*.java"), recursive=True)


t0 = time.time()
cp = [p for p in lines("cp.txt") if os.path.exists(p) and not p.endswith("/transformed/android.jar")]
tests = [p for p in lines("tests.txt") if os.path.exists(p)]
jars = [p for p in cp if p not in tests]
props = [l for l in open(os.path.join(cpdir, "deps.txt")).read().splitlines() if "=" in l]
with open(os.path.join(out, "deps.properties"), "w") as o:
    for l in props:
        k, v = l.split("=", 1)
        dst, s = framework(v)
        print(f"{os.path.basename(dst)}: {s:.0f} s, {os.path.getsize(dst) >> 20} MB", flush=True)
        o.write(k + "=" + dst + "\n")

def quiet(b):
    """AWT's initIDs() natives and loadLibraries() bodies emptied: the pure Java of java.awt then needs no library."""
    k, p, i, pool = struct.unpack_from(">H", b, 8)[0], 10, 1, {}
    while i < k:
        t = b[p]
        if t == 1:
            l = struct.unpack_from(">H", b, p + 1)[0]
            pool[i] = b[p + 3:p + 3 + l]
            p += 3 + l
        else:
            p += 1 + SIZE[t]
            i += t in (5, 6)
        i += 1
    names = {v: n for n, v in pool.items()}
    if b"initIDs" not in names and b"loadLibraries" not in names:
        return b
    p += 6
    p += 2 + 2 * struct.unpack_from(">H", b, p)[0]
    o = None
    for kind in range(2):
        c = struct.unpack_from(">H", b, p)[0]
        p += 2
        if kind == 1:
            o = bytearray(b[:p])
        for _ in range(c):
            q = p
            acc, nm, ds, a = struct.unpack_from(">4H", b, p)
            p += 8
            for _ in range(a):
                p += 6 + struct.unpack_from(">I", b, p + 2)[0]
            if kind == 1:
                if pool[nm] in (b"initIDs", b"loadLibraries") and pool[ds] == b"()V" and b"Code" in names:
                    code = struct.pack(">HHI", 0, 1, 1) + b"\xb1" + struct.pack(">HH", 0, 0)
                    o += struct.pack(">4H", acc & ~0x100, nm, ds, 1) + struct.pack(">HI", names[b"Code"], len(code)) + code
                else:
                    o += b[q:p]
    return bytes(o) + b[p:]


def awt():
    """The JDK's own java.awt geometry, colours and in-memory images, which Android has none of."""
    x = os.path.join(fw, "awt-x")
    home = os.environ["JAVA_HOME"]
    if not os.path.isdir(x):
        subprocess.run([home + "/bin/jmod", "extract", "--dir", x, home + "/jmods/java.desktop.jmod"], check=True)
    b = os.path.join(fw, "base-x")
    if not os.path.isdir(b):
        subprocess.run([home + "/bin/jmod", "extract", "--dir", b, home + "/jmods/java.base.jmod"], check=True)
    want = re.compile(r"(java/awt/(geom|image|color)/[^/]+|sun/awt/geom/[^/]+|sun/awt/image/(\w*Raster|\w*BandedRaster|BytePackedRaster|SunWritableRaster\S*)"
                      r"|java/awt/(Shape|Rectangle|Point|Dimension|Color|Paint|PaintContext|ColorPaintContext|Transparency|Image\S*|Graphics|Graphics2D|RenderingHints\S*|Insets|Composite|AlphaComposite|Stroke)|sun/awt/SunHints\S*|sun/awt/image/SurfaceManager\S*|sun/java2d/cmm/(Profile|ProfileDeferralInfo)|sun/java2d/StateTrack\S*"
                      r"|javax/imageio/\S*|com/sun/imageio/\S*)\.class")
    c = {n: quiet(f()) for n, f in entries(os.path.join(x, "classes")) if want.fullmatch(n)}
    c.update((n, f()) for n, f in entries(os.path.join(b, "classes")) if re.fullmatch(r"jdk/internal/util/ByteArray(LittleEndian)?\.class", n))
    c.update(javac(sources("awt"), os.path.join(out, "c-awt"), "--patch-module", "java.desktop=" + os.path.join(here, "awt")))
    return c


boot = javac(sources("boot"), os.path.join(out, "c-boot"), "--patch-module", "java.base=" + os.path.join(here, "boot"))
extra = awt()
print(f"{len(extra)} java.awt classes")
dex({**extra, **boot}, "boot.jar")
robo = [p for p in jars if p.endswith(".jar")]
fw0 = props[0].split("=", 1)[1]
shadow = javac(sources("shadow"), os.path.join(out, "c-shadow"), "--release", "17", "-cp", ":".join(robo + [android]))
probe = javac(sources("probe"), os.path.join(out, "c-probe"), "--release", "17", "-cp", ":".join([os.path.join(out, "c-shadow")] + robo + [android]))
dex({**shadow, **probe}, "shadow.jar", "--lib", android)

res, services, libs = {}, {}, {}
for p in tests + jars:
    for n, f in entries(p):
        if n.startswith(("META-INF/versions/", "META-INF/MANIFEST")) or n.endswith((".SF", ".RSA", ".DSA", "module-info.class")):
            continue
        if n.endswith(".class"):
            if p not in tests and n not in shadow:
                libs.setdefault(n, f)
        elif n.startswith("META-INF/services/"):
            services.setdefault(n, []).append(f())
        else:
            res.setdefault(n, f)
rdir = os.path.join(out, "res")
shutil.rmtree(rdir, ignore_errors=True)
for n, b in [(n, f()) for n, f in res.items()] + [(n, b"\n".join(v) + b"\n") for n, v in services.items()]:
    if n.endswith(".so"):  # Robolectric's library and Conscrypt's
        b = b.replace(*FD)
    q = os.path.join(rdir, n)
    os.makedirs(os.path.dirname(q), exist_ok=True)
    try:
        open(q, "wb").write(b)
    except OSError as e:
        print("resource", n, e)
print(f"{len(libs)} library classes, {len(res)} resources, {time.time() - t0:.0f} s", flush=True)
t = {n: f() for p in tests for n, f in entries(p) if n.endswith(".class")}
with open(os.path.join(out, "classes.txt"), "w") as o:
    for n, b in sorted(t.items()):
        if "$" not in n and b"RobolectricTestRunner" in b or b"runners/AndroidJUnit4" in b and "$" not in n:
            o.write(n[:-6].replace("/", ".") + "\n")
stubs = [p for p in lines("cp.txt") if p.endswith("/transformed/android.jar")]
dex({n: f() for p in stubs for n, f in entries(p) if n.endswith(".class") and not n.startswith("java/")}, "stubs.jar")
libs = {n: patch(f(), None) for n, f in libs.items()}
d = dex(libs, "libs.jar", "--lib", android)
print(f"libs.jar: {len(d)} left out, {time.time() - t0:.0f} s", flush=True)
d = dex(dexable(t), "tests.jar", "--lib", android)
print(f"tests.jar: {len(t)} classes, {len(d)} left out, {time.time() - t0:.0f} s", flush=True)
