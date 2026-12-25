"""trim.py <in.trace> <out.trace>: cut a real ART method trace down to a test fixture.

Keeps every record of the methods that matter to the composable summary (the sample app's own
methods, every method with a composable's signature, every method that called
startRestartGroup or skipToGroupEnd, those two methods themselves in the composer and in the
slot reader, and Recomposer.performRecompose) and drops every other method's records and names. Enter/exit pairs stay whole, since a method is kept or dropped
as a unit; times and ids are untouched. Works on both formats."""
import re
import struct
import sys

src, dst = sys.argv[1], sys.argv[2]
d = open(src, 'rb').read()


def keep(line):
    f = line.split('\t')
    if len(f) < 4:
        return False
    cls, name = f[1], f[2]
    # Whatever called startRestartGroup or skipToGroupEnd, so each start and skip keeps its caller,
    # and every method with a composable's signature.
    if int(f[0], 16) in parents or 'Landroidx/compose/runtime/Composer;I' in f[3]:
        return True
    if cls.startswith('dev.simee.'):
        return True
    if cls == 'androidx.compose.foundation.text.BasicTextKt':
        return True
    if cls == 'androidx.compose.runtime.internal.ComposableLambdaImpl' and name == 'invoke':
        return True
    if cls.startswith('androidx.compose.runtime.') and name in ('startRestartGroup', 'skipToGroupEnd'):
        return True
    if cls == 'androidx.compose.runtime.Recomposer' and name == 'performRecompose':
        return True
    return False


def all_records(d):
    """Yields (tid, method id, action) of every record, and fills `names` (id -> line)."""
    if d[:4] == b'SLOW':
        off = struct.unpack('<H', d[6:8])[0]
        recsize = struct.unpack('<H', d[16:18])[0]
        p = off
        while p + 2 <= len(d):
            tid, = struct.unpack('<H', d[p:p + 2])
            if tid == 0:
                op = d[p + 2]
                if op == 1:
                    ln, = struct.unpack('<H', d[p + 3:p + 5])
                    line = d[p + 5:p + 5 + ln].decode('utf-8', 'replace').rstrip('\n')
                    names[int(line.split('\t')[0], 16)] = line
                    p += 5 + ln
                elif op == 2:
                    p += 7 + struct.unpack('<H', d[p + 5:p + 7])[0]
                else:
                    p += 7 + struct.unpack('<I', d[p + 3:p + 7])[0]
                continue
            m = struct.unpack('<I', d[p + 2:p + 6])[0]
            yield tid, m & ~3, m & 3
            p += recsize
    else:
        i = d.index(b'*end\n')
        for l in d[:i].decode('utf-8', 'replace').split('*methods\n')[1].split('\n'):
            if '\t' in l:
                names[int(l.split('\t')[0], 16)] = l
        b = d[i + 5:]
        off = struct.unpack('<H', b[6:8])[0]
        recsize = struct.unpack('<H', b[16:18])[0]
        for k in range((len(b) - off) // recsize):
            p = off + k * recsize
            tid, m = struct.unpack('<HI', b[p:p + 6])
            yield tid, m & ~3, m & 3


names = {}
parents = set()
stacks = {}
for tid, mid, act in all_records(d):
    st = stacks.setdefault(tid, [])
    if act == 0:
        f = names.get(mid, '').split('\t')
        if st and len(f) > 2 and f[2] in ('startRestartGroup', 'skipToGroupEnd') and f[1].startswith('androidx.compose.runtime.'):
            parents.add(st[-1])
        st.append(mid)
    elif st and st[-1] == mid:
        st.pop()

out = bytearray()
kept_ids = set()
n_in = n_out = 0
if d[:4] == b'SLOW':
    off = struct.unpack('<H', d[6:8])[0]
    recsize = struct.unpack('<H', d[16:18])[0]
    out += d[:off]
    p = off
    while p + 2 <= len(d):
        tid, = struct.unpack('<H', d[p:p + 2])
        if tid == 0:
            op = d[p + 2]
            if op == 1:
                ln, = struct.unpack('<H', d[p + 3:p + 5])
                line = d[p + 5:p + 5 + ln].decode('utf-8', 'replace')
                if keep(line.rstrip('\n')):
                    kept_ids.add(int(line.split('\t')[0], 16))
                    out += d[p:p + 5 + ln]
                p += 5 + ln
            elif op == 2:
                t, ln = struct.unpack('<HH', d[p + 3:p + 7])
                out += d[p:p + 7 + ln]
                p += 7 + ln
            elif op == 3:
                ln, = struct.unpack('<I', d[p + 3:p + 7])
                text = d[p + 7:p + 7 + ln].decode('utf-8', 'replace')
                head, methods = text.split('*methods\n')
                lines = [l for l in methods.split('\n') if keep(l)]
                text = (head + '*methods\n' + '\n'.join(lines) + '\n').encode()
                out += d[p:p + 3] + struct.pack('<I', len(text)) + text
                p += 7 + ln
            else:
                raise SystemExit(f'unknown op {op} at {p}')
            continue
        mid = struct.unpack('<I', d[p + 2:p + 6])[0] & ~3
        n_in += 1
        if mid in kept_ids:
            out += d[p:p + recsize]
            n_out += 1
        p += recsize
else:
    i = d.index(b'*end\n')
    txt = d[:i].decode('utf-8', 'replace')
    head, methods = txt.split('*methods\n')
    lines = [l for l in methods.split('\n') if keep(l)]
    kept_ids = {int(l.split('\t')[0], 16) for l in lines}
    b = d[i + 5:]
    magic, ver, off = struct.unpack('<IHH', b[:8])
    recsize = struct.unpack('<H', b[16:18])[0]
    body = bytearray(b[:off])
    for k in range((len(b) - off) // recsize):
        p = off + k * recsize
        mid = struct.unpack('<I', b[p + 2:p + 6])[0] & ~3
        n_in += 1
        if mid in kept_ids:
            body += b[p:p + recsize]
            n_out += 1
    head = re.sub(r'num-method-calls=\d+', f'num-method-calls={n_out}', head)
    out += (head + '*methods\n' + '\n'.join(lines) + '\n*end\n').encode() + body
open(dst, 'wb').write(out)
print(f'{src}: {n_in} records -> {n_out}, {len(d)} bytes -> {len(out)}')
