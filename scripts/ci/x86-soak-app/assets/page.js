// What the soak's WebView works out. Every answer is exact on any correct CPU: integers, and IEEE operations that must round
// one way (+, *, / and square root). The loops run long enough for V8 to compile them, so a translator meets code made and
// remade while it runs. `expected` in Main.java is what node prints for `work()`.
function mix(hash, value) {
  hash = Math.imul(hash ^ (value & 0xffff), 0x01000193);
  return Math.imul(hash ^ (value >>> 16), 0x01000193);
}

function integers(rounds) {
  let x = 0x12345678, hash = 0x811c9dc5 | 0;
  for (let i = 0; i < rounds; i++) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    hash = mix(hash, x);
    if ((x & 1023) === 0) hash = mix(hash, (x / ((i & 255) + 1)) | 0);
  }
  return hash >>> 0;
}

function floats(rounds) {
  const a = new Float64Array(1024), f = new Float32Array(1024);
  for (let i = 0; i < a.length; i++) a[i] = i + 0.1;
  for (let r = 0; r < rounds; r++) {
    for (let i = 0; i < a.length; i++) {
      a[i] = Math.sqrt(a[i] * 1.0000001 + a[(i + 7) & 1023] / 3);
      f[i] = f[i] * 0.5 + a[i];
    }
  }
  let hash = 0x811c9dc5 | 0;
  for (const words of [new Int32Array(a.buffer), new Int32Array(f.buffer)]) for (const w of words) hash = mix(hash, w);
  return hash >>> 0;
}

// The same function under types that change: compiled for integers, thrown away, compiled again.
function add(a, b) {
  return a + b;
}

function types(rounds) {
  let n = 0, d = 0.5, s = "";
  for (let i = 0; i < rounds; i++) n = add(n, i) | 0;
  for (let i = 0; i < rounds; i++) d = add(d, 0.25);
  for (let i = 0; i < 2000; i++) s = add(s, String.fromCharCode(97 + (i % 26)));
  for (let i = 0; i < rounds; i++) n = add(n, i ^ 5) | 0;
  const words = s.replace(/[aeiou]/g, "-").split("-");
  const sorted = JSON.parse(JSON.stringify(words.map((w, i) => ({ w, i })))).sort((a, b) => (a.w < b.w ? -1 : a.w > b.w ? 1 : a.i - b.i));
  let hash = mix(n, d * 4);
  for (const { w, i } of sorted) hash = mix(hash, w.length * 65536 + i);
  return hash >>> 0;
}

// Code made at run time, over and over: `new Function` with another constant each time.
function made(count) {
  let hash = 0;
  for (let c = 1; c <= count; c++) {
    const f = new Function("n", `let x = ${c}; for (let i = 0; i < n; i++) x = Math.imul(x, ${2 * c + 1}) + i | 0; return x;`);
    hash = mix(hash, f(3000));
  }
  return hash >>> 0;
}

function work() {
  return [integers(3000000), floats(400), types(200000), made(150)].map((n) => n.toString(16)).join("-");
}
if (typeof module !== "undefined") module.exports = { work };
