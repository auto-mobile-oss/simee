import assert from "node:assert/strict";
import test from "node:test";
import { source } from "./source.mjs";

const { inks, paint, paintParts } = await source("lanes");
const { fit } = await source("stage");
const { asPlayerError, PlayerError, visible } = await source("errors");
const { Events } = await source("events");

const theme = {
  dark: false, background: "bg", foreground: "fg", muted: "muted", mutedForeground: "mutedfg", border: "border", primary: "primary",
  destructive: "bad", charts: ["c1", "c2", "c3", "c4", "c5"], fontFamily: "x",
};

/** A 2D context that writes down what was painted. */
function context() {
  const out = [];
  const g = { globalAlpha: 1, measureText: (t) => ({ width: [...t].length * 6 }) };
  for (const f of ["fillRect", "fillText", "arc", "lineTo", "fill", "stroke", "beginPath"]) g[f] = (...a) => out.push([f, ...a, g.fillStyle].slice(0, 6));
  return { g, out: (name) => out.filter(([f]) => f === name) };
}

test("each shape of a drawing is painted, and a path's points aren't taken for shapes", () => {
  const roles = [{ role: "video" }, { role: "label" }, { role: "metric", metric: "cpu.pct" }, { role: "dot", track: "network", tone: "failed" }];
  const ink = inks(roles, ["frames.fps", "cpu.pct"], theme);
  assert.deepEqual(ink.map((i) => i.color), ["mutedfg", "mutedfg", "c2", "bad"]);
  const { g, out } = context();
  const drawing = Float32Array.of(
    0, 0, 1, 2, 30, 4, 0, 0,
    3, 2, 3, 0, 0, 0, 1.5, 0, 0, 0, 1, 1, 2, 2,
    2, 3, 9, 9, 9, 9, 6, 0,
    1, 0, 5, 0, 5, 20, 1, 0,
    4, 1, 10, 10, 30, 12, 0, 0,
    4, 1, 10, 10, 3, 12, 0, 1,
  );
  paint(g, drawing, ["a long label", "x"], ink, 2);
  assert.deepEqual(out("fillRect"), [["fillRect", 1, 2, 30, 4, "mutedfg"], ["fillRect", 4.5, 0, 1, 20, "mutedfg"]]);
  assert.equal(out("lineTo").length, 3);
  assert.deepEqual(out("arc")[0].slice(1, 4), [9, 9, 3]);
  assert.deepEqual(out("fillText").map((t) => t[1]), ["a lo…"], "cut to its room, and left out where there is none");
});

test("a client's marks have its color, or the theme's, and a failure is always the theme's", () => {
  const roles = [0, 1, 2].flatMap((client) => ["plain", "failed"].map((tone) => ({ role: client ? "bar" : "dot", track: "client", client, tone })));
  const colors = (clients) => inks(roles, [], theme, clients).map((i) => i.color);
  assert.deepEqual(colors(["#3366ff", null]), ["#3366ff", "bad", "c3", "bad", "c3", "bad"]);
  assert.deepEqual(colors(undefined), ["c3", "bad", "c3", "bad", "c3", "bad"]);
});

test("the video's band tells a foldable's screens apart, and only a foldable's", () => {
  const part = (t0, t1, display) => ({ t0, t1, display, width: 1, height: 1 });
  const band = { name: "video", label: "Video", y: 16, height: 28 };
  const drawn = (...parts) => {
    const { g, out } = context();
    paintParts(g, parts, band, (t) => t * 100, 400, theme);
    return out;
  };
  const out = drawn(part(0, 1, "outer"), part(1, 3, "inner"), part(3, 3.1, "outer"), part(5, 6, "inner"));
  assert.deepEqual(out("fillText").map((t) => t.slice(1, 3)), [["Outer", 6], ["Inner", 106]], "none without room, or off screen");
  assert.deepEqual(out("fillRect").filter((r) => r[5] === "mutedfg"), [["fillRect", 100, 18, 200, 24, "mutedfg"]]);
  assert.equal(drawn(part(0, 1, "inner"), part(1, 3, "inner"))("fillText").length, 0);
});

test("two screens stand side by side in a wide stage and one above the other in a narrow one", () => {
  const [outer, inner] = [{ width: 1398, height: 2034 }, { width: 2853, height: 2007 }];
  const wide = fit([outer, inner], { width: 1200, height: 500 });
  const narrow = fit([outer, inner], { width: 360, height: 700 });
  assert.deepEqual([wide.column, narrow.column], [false, true]);
  assert.ok(wide.scale * 2034 <= 468 && wide.scale * (1398 + 2853) + 16 <= 1168);
  assert.equal(fit([outer], { width: 10, height: 10 }).scale, 0);
});

test("text that hides or turns around what is beside it is written out", () => {
  assert.equal(visible("a\u202eb\u0000c\u200bd\u2066"), "a\\u{202e}b\\u{0}c\\u{200b}d\\u{2066}");
  assert.equal(visible("naïve 文字 👩‍💻\n\t"), "naïve 文字 👩‍💻\n\t");
});

test("an error keeps its code, and `changed` is never told", () => {
  const core = Object.assign(new Error("too big"), { name: "RecordingError", code: "limit" });
  assert.equal(asPlayerError(core, "format").code, "limit");
  assert.equal(asPlayerError(new Error("x"), "gpu").code, "gpu");
  assert.deepEqual(new PlayerError("changed", "a\u202e").told, { code: "fetch", message: "a\\u{202e}" });
});

test("a listener that throws doesn't stop the others", (t) => {
  const thrown = [];
  globalThis.reportError = (e) => thrown.push(e.message);
  t.after(() => delete globalThis.reportError);
  const events = new Events();
  const seen = [];
  events.on("select", () => {
    throw new Error("mine");
  });
  const off = events.on("select", (e) => seen.push(e));
  events.emit("select", null);
  off();
  events.emit("select", null);
  assert.deepEqual([seen, thrown], [[null], ["mine", "mine"]]);
});
