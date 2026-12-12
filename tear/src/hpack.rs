//! `hpack`: simee's two HPACK decoders, `emu_proto::grpc::hpack::Decoder` (the emulator's gRPC
//! server, as `sim_core::grpc::hpack`) and `sim_netshape::hpack::Decoder` (the traffic
//! observer), fed the same connection's header blocks and checked against a reference encoder in
//! the model that keeps RFC 7541's dynamic table (insertion, eviction by size, size updates).
//!
//! A block is built field by field (indexed static and dynamic entries, the three literal kinds
//! with a static or a new name, raw or Huffman strings from RFC 7541 Appendix C.4, an entry
//! larger than the whole table) and ends with `End`, which decodes it in both. A dynamic index
//! names an entry by the reference table, so a decoder whose table drifted (wrong eviction, a
//! size update applied wrong, a lost insert) decodes a different field in a later block.
//!
//! Invariants:
//! - `same-fields`: both decoders decode every block to the fields the encoder wrote.
//! - `no-panic`: a block of arbitrary bytes, to fresh decoders, is an error or fields, never a panic.
//!
//! `--plant-bug` gives the gRPC decoder a fresh table for every block (a decoder per stream).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::grpc::hpack as grpc;
use sim_netshape::hpack as netshape;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "decoder-per-block";
/// The table size both sides start with (SETTINGS_HEADER_TABLE_SIZE's default).
const TABLE: usize = 4096;

/// Strings with their Huffman coding from RFC 7541 C.4, and plain ones (index 4 on: raw only).
const STRINGS: [(&str, &str); 4] = [
    ("www.example.com", "f1e3c2e5f23a6ba0ab90f4ff"),
    ("no-cache", "a8eb10649cbf"),
    ("custom-key", "25a849e95ba97d7f"),
    ("custom-value", "25a849e95bb8e8b4bf"),
];
const PLAIN: [&str; 2] = ["", "x-simee"];
/// Static entries the model indexes: `:method GET`, `:path /`, `:status 200`, `cache-control`.
const STATIC: [(usize, &str, &str); 4] = [(2, ":method", "GET"), (4, ":path", "/"), (8, ":status", "200"), (24, "cache-control", "")];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Kind {
    /// With incremental indexing (`01`): the field joins the table.
    Indexing,
    /// Without indexing (`0000`).
    Without,
    /// Never indexed (`0001`).
    Never,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Name {
    /// A static entry's name (`STATIC[i]`).
    Static(u8),
    /// A dynamic entry's name, by its position in the reference table (newest first).
    Dynamic(u8),
    /// A literal name: `STRINGS[i]` (Huffman or raw) or past them `PLAIN`.
    New { s: u8, huff: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Static {
        i: u8,
    },
    Dynamic {
        k: u8,
    },
    Literal {
        kind: Kind,
        name: Name,
        value: u8,
        huff: bool,
    },
    /// A field larger than the table: inserting it empties the table (RFC 7541 4.4).
    Huge,
    /// A dynamic table size update (only at a block's start, as RFC 7541 4.2 says).
    Size {
        max: u16,
    },
    End,
    /// Arbitrary bytes to fresh decoders.
    Junk {
        seed: u32,
    },
}

struct Reference {
    table: VecDeque<(String, String)>,
    size: usize,
    max: usize,
}

impl Reference {
    fn insert(&mut self, name: &str, value: &str) {
        let size = name.len() + value.len() + 32;
        while self.size + size > self.max {
            let Some((n, v)) = self.table.pop_back() else { break };
            self.size -= n.len() + v.len() + 32;
        }
        if size <= self.max {
            self.size += size;
            self.table.push_front((name.to_owned(), value.to_owned()));
        }
    }

    fn resize(&mut self, max: usize) {
        self.max = max;
        while self.size > self.max {
            let Some((n, v)) = self.table.pop_back() else { break };
            self.size -= n.len() + v.len() + 32;
        }
    }
}

pub struct Bench {
    reference: Reference,
    grpc: grpc::Decoder,
    netshape: netshape::Decoder,
    block: Vec<u8>,
    want: Vec<(String, String)>,
    blocks: u32,
    planted: bool,
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(0)).collect()
}

/// RFC 7541 5.1: `v` with an `n`-bit prefix after `flags`.
fn put_integer(out: &mut Vec<u8>, flags: u8, n: u8, mut v: usize) {
    let mask = (1usize << n) - 1;
    if v < mask {
        out.push(flags | v as u8);
        return;
    }
    out.push(flags | mask as u8);
    v -= mask;
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// String `s` (an index into `STRINGS` then `PLAIN`), and its encoding.
fn put_string(out: &mut Vec<u8>, s: u8, huff: bool) -> String {
    let s = usize::from(s) % (STRINGS.len() + PLAIN.len());
    let (text, coded) = match STRINGS.get(s) {
        Some((text, h)) if huff => (*text, Some(hex(h))),
        Some((text, _)) => (*text, None),
        None => (PLAIN[s - STRINGS.len()], None),
    };
    match coded {
        Some(bytes) => {
            put_integer(out, 0x80, 7, bytes.len());
            out.extend_from_slice(&bytes);
        }
        None => {
            put_integer(out, 0, 7, text.len());
            out.extend_from_slice(text.as_bytes());
        }
    }
    text.to_owned()
}

fn breach(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

pub struct HpackHost;

impl Host for HpackHost {
    type App = Bench;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Bench, Failure> {
        Ok(Bench {
            reference: Reference { table: VecDeque::new(), size: 0, max: TABLE },
            grpc: grpc::Decoder::new(TABLE),
            netshape: netshape::Decoder::default(),
            block: Vec::new(),
            want: Vec::new(),
            blocks: 0,
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, b: &mut Bench, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Static { i } => {
                let (index, n, v) = STATIC[usize::from(i) % STATIC.len()];
                put_integer(&mut b.block, 0x80, 7, index);
                b.want.push((n.into(), v.into()));
                json!({ "static": index })
            }
            Act::Dynamic { k } => {
                let Some((n, v)) = b.reference.table.get(usize::from(k)).cloned() else { return Ok(json!({ "skip": true })) };
                put_integer(&mut b.block, 0x80, 7, 62 + usize::from(k));
                b.want.push((n, v));
                json!({ "dynamic": 62 + usize::from(k) })
            }
            Act::Literal { kind, name, value, huff } => {
                let (flags, prefix) = match kind {
                    Kind::Indexing => (0x40, 6),
                    Kind::Without => (0x00, 4),
                    Kind::Never => (0x10, 4),
                };
                let name = match name {
                    Name::Static(i) => {
                        let (index, n, _) = STATIC[usize::from(i) % STATIC.len()];
                        put_integer(&mut b.block, flags, prefix, index);
                        n.to_owned()
                    }
                    Name::Dynamic(k) => {
                        let Some((n, _)) = b.reference.table.get(usize::from(k)).cloned() else { return Ok(json!({ "skip": true })) };
                        put_integer(&mut b.block, flags, prefix, 62 + usize::from(k));
                        n
                    }
                    Name::New { s, huff } => {
                        put_integer(&mut b.block, flags, prefix, 0);
                        put_string(&mut b.block, s, huff)
                    }
                };
                let value = put_string(&mut b.block, value, huff);
                if matches!(kind, Kind::Indexing) {
                    b.reference.insert(&name, &value);
                }
                b.want.push((name, value));
                json!({ "literal": true, "table": b.reference.table.len() })
            }
            Act::Huge => {
                let value = "v".repeat(TABLE);
                put_integer(&mut b.block, 0x40, 6, 0);
                put_integer(&mut b.block, 0, 7, 4);
                b.block.extend_from_slice(b"huge");
                put_integer(&mut b.block, 0, 7, value.len());
                b.block.extend_from_slice(value.as_bytes());
                b.reference.insert("huge", &value);
                b.want.push(("huge".into(), value));
                json!({ "huge": true, "table": b.reference.table.len() })
            }
            Act::Size { max } => {
                if !b.block.is_empty() {
                    return Ok(json!({ "skip": true }));
                }
                let max = usize::from(max).min(TABLE);
                put_integer(&mut b.block, 0x20, 5, max);
                b.reference.resize(max);
                json!({ "size": max, "table": b.reference.table.len() })
            }
            Act::End => {
                let (block, want) = (std::mem::take(&mut b.block), std::mem::take(&mut b.want));
                if b.planted {
                    b.grpc = grpc::Decoder::new(TABLE);
                }
                let got = b.grpc.decode(&block).map_err(|e| breach("same-fields", format!("gRPC's decoder: {e} on block {}", b.blocks)))?;
                if got != want {
                    return Err(breach("same-fields", format!("gRPC's decoder read {got:?}, the encoder wrote {want:?}")));
                }
                let got = b
                    .netshape
                    .decode(&block)
                    .map_err(|e| breach("same-fields", format!("netshape's decoder: {e} on block {}", b.blocks)))?;
                if got != want {
                    return Err(breach("same-fields", format!("netshape's decoder read {got:?}, the encoder wrote {want:?}")));
                }
                b.blocks += 1;
                json!({ "fields": want.len(), "bytes": block.len() })
            }
            Act::Junk { seed } => {
                // A small xorshift: arbitrary bytes, the same for a seed.
                let mut x = seed | 1;
                let bytes: Vec<u8> = (0..24)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 17;
                        x ^= x << 5;
                        x as u8
                    })
                    .collect();
                let run = std::panic::catch_unwind(|| {
                    let _ = grpc::Decoder::new(TABLE).decode(&bytes);
                    let _ = netshape::Decoder::default().decode(&bytes);
                });
                if run.is_err() {
                    return Err(breach("no-panic", format!("a decoder panicked on {bytes:02x?}")));
                }
                json!({ "junk": seed })
            }
        })
    }

    fn observe(&self, b: &Bench, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "table": b.reference.table.len(), "size": b.reference.size, "max": b.reference.max, "pending": b.want.len() }))
    }
}

pub struct HpackTest;

impl Test for HpackTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "hpack".into(),
            description: Some("simee's two HPACK decoders against a reference dynamic table, block after block".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["hpack".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("hpack", HpackHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for i in 0..STATIC.len() as u8 {
            c.push(Choice::exact(Act::Static { i }));
        }
        for k in 0..4 {
            c.push(Choice::exact(Act::Dynamic { k }).weight(3));
        }
        for (kind, w) in [(Kind::Indexing, 4), (Kind::Without, 1), (Kind::Never, 1)] {
            for value in 0..6u8 {
                let huff = value % 2 == 0;
                c.push(Choice::exact(Act::Literal { kind, name: Name::New { s: (value + 2) % 6, huff: !huff }, value, huff }).weight(w));
            }
            c.push(Choice::exact(Act::Literal { kind, name: Name::Static(3), value: 1, huff: true }).weight(w));
            c.push(Choice::exact(Act::Literal { kind, name: Name::Dynamic(0), value: 3, huff: false }).weight(w));
            c.push(Choice::exact(Act::Literal { kind, name: Name::Dynamic(2), value: 0, huff: true }).weight(w));
        }
        c.push(Choice::exact(Act::Huge));
        for max in [0, 64, 120, 4096] {
            c.push(Choice::exact(Act::Size { max }));
        }
        c.push(Choice::exact(Act::End).weight(8));
        for seed in [1, 7, 99, 1234, 65_537] {
            c.push(Choice::exact(Act::Junk { seed }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("hpack", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
