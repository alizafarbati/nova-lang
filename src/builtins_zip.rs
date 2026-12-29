//! Nova archive builtins (v0.10, wave 15) - extension module.
//!
//! Follows the frozen stdlib-module contract used by `builtins_json.rs`:
//! `names()` / `docs()` / `call(rel, args)`, where `rel` is the 0-based index
//! into `names()` and `docs()[i].name == names()[i]` for every i.
//!
//! Design notes
//! ------------
//! * RFC 1951 DEFLATE is implemented from scratch in both directions: the
//!   encoder is LZ77 (32 KiB window, hash chains, greedy matching) emitting a
//!   single fixed-Huffman block; the decoder (`inflate`) handles stored, fixed
//!   and dynamic Huffman blocks and is the same code used by zip and gzip
//!   extraction. The decoder is validated against archives produced by
//!   PowerShell/.NET (`Compress-Archive`, `GZipStream`), embedded as test
//!   fixtures.
//! * `zip_create(path, entries)` writes a ZIP archive (deflate entries, UTF-8
//!   name flag, 1980-01-01 timestamps so archives are reproducible) from a map
//!   of entry name to string content; names ending in "/" become empty
//!   directory entries. `zip_extract(path)` reads it back as a map of entry
//!   name to content string, using the central directory (so data-descriptor
//!   archives work), verifying each entry's size and CRC-32. Entries must be
//!   stored or deflated; encrypted and zip64 archives are rejected. Entry
//!   contents that are not valid UTF-8 are returned lossily.
//! * `gzip_compress(s)` / `gzip_decompress(s)` are RFC 1952 (gzip) over the
//!   same DEFLATE codec. Because Nova strings are UTF-8 text, the compressed
//!   bytes travel as a binary-safe string: each byte maps to the code point of
//!   the same value (U+0000..U+00FF) and `gzip_decompress` reverses that
//!   mapping. `gzip_decompress` also accepts real gzip data (e.g. from .NET);
//!   it verifies CRC-32 and length, skips optional header fields, and
//!   concatenates multi-member streams. Decompressed bytes that are not valid
//!   UTF-8 are returned lossily.
//! * All decoding is bounds-checked and capped at [`MAX_INFLATE`] bytes of
//!   output per stream, so a malicious archive errors instead of exhausting
//!   memory. Errors read `<name>: <reason>`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::BuiltinDoc;
use crate::value::{map_set, Value};

const NAMES: &[&str] = &[
    "zip_create",
    "zip_extract",
    "gzip_compress",
    "gzip_decompress",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "zip_create", signature: "zip_create(path, entries) -> nil", description: "Write a ZIP archive at path from a map of entry name to string content: every entry is DEFLATE-compressed, names are stored as UTF-8 (a name ending in '/' becomes an empty directory entry), and timestamps are fixed at 1980-01-01 so identical input yields identical archives.", category: "archive" },
    BuiltinDoc { name: "zip_extract", signature: "zip_extract(path) -> map", description: "Read the ZIP archive at path into a map of entry name to content string (directory entries skipped): stored and deflated entries are supported via the central directory, each entry's size and CRC-32 is verified, encrypted and zip64 archives are rejected, and non-UTF-8 contents are decoded lossily.", category: "archive" },
    BuiltinDoc { name: "gzip_compress", signature: "gzip_compress(s) -> string", description: "Compress s (its UTF-8 bytes) as a gzip (RFC 1952) member: the result is a binary-safe string where each compressed byte maps to the code point of the same value (U+0000..U+00FF), suitable as input to gzip_decompress.", category: "archive" },
    BuiltinDoc { name: "gzip_decompress", signature: "gzip_decompress(s) -> string", description: "Decompress gzip data: s is either the binary-safe string returned by gzip_compress (each code point U+0000..U+00FF is one byte) or real gzip bytes; optional header fields are skipped, concatenated members are joined, and the CRC-32 and length trailer of every member are verified before returning the text (non-UTF-8 output is decoded lossily).", category: "archive" },
];

/// Builtin names in dispatch order. Relative id = index into this slice.
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for this module. `rel` is the 0-based index into `names()`.
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    let name = match NAMES.get(rel as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown builtin id {}", rel)),
    };
    match name {
        "zip_create" => b_zip_create(&args),
        "zip_extract" => b_zip_extract(&args),
        "gzip_compress" => b_gzip_compress(&args),
        "gzip_decompress" => b_gzip_decompress(&args),
        _ => Err(format!("unknown builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Largest expanded size any decoder will produce for one stream.
const MAX_INFLATE: usize = 64 * 1024 * 1024;
/// Aggregate cap across all entries extracted by one `zip_extract` call.
const MAX_TOTAL_INFLATE: usize = 256 * 1024 * 1024;

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

/// A fresh map plus the cell backing it.
fn map_new() -> (Value, Rc<RefCell<Vec<(Value, Value)>>>) {
    let cell = Rc::new(RefCell::new(Vec::new()));
    (Value::Map(cell.clone()), cell)
}

fn arity(name: &str, args: &[Value], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{} expects {} argument(s)", name, n))
    } else {
        Ok(())
    }
}

fn need_str(name: &str, v: &Value) -> Result<Rc<String>, String> {
    v.as_str()
        .ok_or_else(|| format!("{} expects a string, got {}", name, v.type_name()))
}

/// Capability gate: zip creation requires fs.write, extraction requires fs.read.
fn fs_perm(perm: crate::capabilities::Perm, name: &str, path: &str) -> Result<(), String> {
    crate::capabilities::check_fs_path(perm, name, path)
}

// ---------------------------------------------------------------------------
// CRC-32 (IEEE 802.3) - same algorithm as the private helper in builtins_crypto
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// DEFLATE (RFC 1951) - shared tables
// ---------------------------------------------------------------------------

/// Base match length for length symbols 257..=285.
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Extra bits for length symbols 257..=285.
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// Base distance for distance symbols 0..=29.
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// Extra bits for distance symbols 0..=29.
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

// ---------------------------------------------------------------------------
// DEFLATE encoder: LZ77 + fixed Huffman
// ---------------------------------------------------------------------------

/// Sliding window / maximum match distance.
const WINDOW: usize = 32 * 1024;
/// Shortest match worth a length/distance pair.
const MIN_MATCH: usize = 3;
/// Longest match DEFLATE can express.
const MAX_MATCH: usize = 258;
/// Hash table buckets for 3-byte prefixes.
const HASH_SIZE: usize = 1 << 15;
/// How many hash-chain candidates one position is compared against.
const MAX_CHAIN: usize = 128;
/// "No position" marker in the hash chains.
const NO_POS: usize = usize::MAX;

/// Bit writer: DEFLATE packs values LSB-first into the byte stream.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    nbits: u32,
}

impl BitWriter {
    fn new() -> BitWriter {
        BitWriter {
            out: Vec::new(),
            acc: 0,
            nbits: 0,
        }
    }

    /// Append the low `count` bits of `value`, least significant bit first.
    fn bits(&mut self, value: u32, count: u32) {
        if count == 0 {
            return;
        }
        self.acc |= ((value as u64) & ((1u64 << count) - 1)) << self.nbits;
        self.nbits += count;
        while self.nbits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.nbits -= 8;
        }
    }

    /// Append a Huffman code: codes are packed most significant bit first, so
    /// the code is bit-reversed into the LSB-first stream.
    fn code(&mut self, code: u32, len: u8) {
        self.bits(code.reverse_bits() >> (32 - len as u32), len as u32);
    }

    /// Flush the trailing partial byte.
    fn finish(mut self) -> Vec<u8> {
        if self.nbits > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// Fixed-Huffman literal/length code for one symbol.
fn fixed_literal_code(sym: u16) -> (u32, u8) {
    match sym {
        0..=143 => (0x30 + sym as u32, 8),
        144..=255 => (0x190 + (sym as u32 - 144), 9),
        256..=279 => (sym as u32 - 256, 7),
        _ => (0xc0 + (sym as u32 - 280), 8),
    }
}

fn write_symbol(bw: &mut BitWriter, sym: u16) {
    let (code, len) = fixed_literal_code(sym);
    bw.code(code, len);
}

/// Emit a match length (3..=258) as its length symbol plus extra bits.
fn write_length(bw: &mut BitWriter, len: usize) {
    let mut idx = 0;
    for (k, base) in LENGTH_BASE.iter().enumerate() {
        if *base as usize <= len {
            idx = k;
        } else {
            break;
        }
    }
    write_symbol(bw, 257 + idx as u16);
    let extra = LENGTH_EXTRA[idx] as u32;
    if extra > 0 {
        bw.bits((len - LENGTH_BASE[idx] as usize) as u32, extra);
    }
}

/// Emit a match distance (1..=32768) as its 5-bit code plus extra bits.
fn write_distance(bw: &mut BitWriter, dist: usize) {
    let mut idx = 0;
    for (k, base) in DIST_BASE.iter().enumerate() {
        if *base as usize <= dist {
            idx = k;
        } else {
            break;
        }
    }
    bw.code(idx as u32, 5);
    let extra = DIST_EXTRA[idx] as u32;
    if extra > 0 {
        bw.bits((dist - DIST_BASE[idx] as usize) as u32, extra);
    }
}

fn hash3(data: &[u8], pos: usize) -> usize {
    let a = data[pos] as usize;
    let b = data[pos + 1] as usize;
    let c = data[pos + 2] as usize;
    ((a << 10) ^ (b << 5) ^ c) & (HASH_SIZE - 1)
}

/// Push one position onto its hash chain (ring-buffered by position).
fn lz_insert(data: &[u8], pos: usize, head: &mut [usize], prev: &mut [usize]) {
    if pos + MIN_MATCH > data.len() {
        return;
    }
    let h = hash3(data, pos);
    prev[pos & (WINDOW - 1)] = head[h];
    head[h] = pos;
}

/// Longest match at `pos` over the hash chain: (length, distance) or (0, 0).
fn lz_match(data: &[u8], pos: usize, head: &[usize], prev: &[usize]) -> (usize, usize) {
    if pos + MIN_MATCH > data.len() {
        return (0, 0);
    }
    let max_len = (data.len() - pos).min(MAX_MATCH);
    let mut best_len = 0;
    let mut best_dist = 0;
    let mut cand = head[hash3(data, pos)];
    let mut chain = MAX_CHAIN;
    while cand != NO_POS && chain > 0 {
        if cand >= pos || pos - cand > WINDOW {
            break;
        }
        let dist = pos - cand;
        let mut len = 0;
        while len < max_len && data[cand + len] == data[pos + len] {
            len += 1;
        }
        if len > best_len {
            best_len = len;
            best_dist = dist;
            if len == max_len {
                break;
            }
        }
        cand = prev[cand & (WINDOW - 1)];
        chain -= 1;
    }
    if best_len >= MIN_MATCH {
        (best_len, best_dist)
    } else {
        (0, 0)
    }
}

/// Raw DEFLATE of `data`: one fixed-Huffman block (valid for any input size).
fn deflate(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.bits(1, 1); // BFINAL
    bw.bits(1, 2); // BTYPE = 01: fixed Huffman
    let mut head = vec![NO_POS; HASH_SIZE];
    let mut prev = vec![NO_POS; WINDOW];
    let mut pos = 0;
    while pos < data.len() {
        let (len, dist) = lz_match(data, pos, &head, &prev);
        if len >= MIN_MATCH {
            write_length(&mut bw, len);
            write_distance(&mut bw, dist);
            for p in pos..pos + len {
                lz_insert(data, p, &mut head, &mut prev);
            }
            pos += len;
        } else {
            write_symbol(&mut bw, data[pos] as u16);
            lz_insert(data, pos, &mut head, &mut prev);
            pos += 1;
        }
    }
    write_symbol(&mut bw, 256); // end of block
    bw.finish()
}

// ---------------------------------------------------------------------------
// DEFLATE decoder (inflate)
// ---------------------------------------------------------------------------

/// Bit reader: LSB-first, matching the encoder's packing.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bitbuf: u64,
    bitcnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> BitReader<'a> {
        BitReader {
            data,
            pos: 0,
            bitbuf: 0,
            bitcnt: 0,
        }
    }

    fn bits(&mut self, count: u32) -> Result<u32, String> {
        if count == 0 {
            return Ok(0);
        }
        while self.bitcnt < count {
            if self.pos >= self.data.len() {
                return Err("unexpected end of compressed data".to_string());
            }
            self.bitbuf |= (self.data[self.pos] as u64) << self.bitcnt;
            self.pos += 1;
            self.bitcnt += 8;
        }
        let value = (self.bitbuf & ((1u64 << count) - 1)) as u32;
        self.bitbuf >>= count;
        self.bitcnt -= count;
        Ok(value)
    }

    /// Drop bits up to the next byte boundary, rewinding buffered whole bytes.
    fn align(&mut self) {
        self.pos -= (self.bitcnt / 8) as usize;
        self.bitbuf = 0;
        self.bitcnt = 0;
    }

    /// Input bytes consumed so far, rounded up to a byte boundary.
    fn consumed(&self) -> usize {
        self.pos - (self.bitcnt / 8) as usize
    }
}

/// Canonical Huffman decoding table (counts per length + symbols in order).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Result<Huffman, String> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l as usize > 15 {
                return Err("invalid huffman code length".to_string());
            }
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        // Over-subscribed codes are invalid; incomplete codes are legal for
        // degenerate alphabets (a single symbol with a 1-bit code).
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err("over-subscribed huffman code".to_string());
            }
        }
        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offsets[l as usize] as usize] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        Ok(Huffman { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=15 {
            code |= br.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid huffman code".to_string())
    }
}

/// The fixed literal/length and distance code tables (RFC 1951 §3.2.6).
fn fixed_tables() -> (Huffman, Huffman) {
    let mut lit_lengths = [0u8; 288];
    for (i, l) in lit_lengths.iter_mut().enumerate() {
        *l = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist_lengths = [5u8; 32];
    (
        Huffman::from_lengths(&lit_lengths).expect("fixed literal table is valid"),
        Huffman::from_lengths(&dist_lengths).expect("fixed distance table is valid"),
    )
}

/// Read the dynamic-Huffman block header (RFC 1951 §3.2.7).
fn dynamic_tables(br: &mut BitReader) -> Result<(Huffman, Huffman), String> {
    let hlit = br.bits(5)? as usize + 257;
    let hdist = br.bits(5)? as usize + 1;
    let hclen = br.bits(4)? as usize + 4;
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut cl_lengths = [0u8; 19];
    for &idx in ORDER.iter().take(hclen) {
        cl_lengths[idx] = br.bits(3)? as u8;
    }
    let cl = Huffman::from_lengths(&cl_lengths)?;
    let mut lengths: Vec<u8> = Vec::with_capacity(hlit + hdist);
    while lengths.len() < hlit + hdist {
        match cl.decode(br)? {
            sym @ 0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or_else(|| "repeat code with no previous length".to_string())?;
                let n = 3 + br.bits(2)? as usize;
                for _ in 0..n {
                    lengths.push(prev);
                }
            }
            17 => {
                let n = 3 + br.bits(3)? as usize;
                for _ in 0..n {
                    lengths.push(0);
                }
            }
            18 => {
                let n = 11 + br.bits(7)? as usize;
                for _ in 0..n {
                    lengths.push(0);
                }
            }
            _ => return Err("invalid code length symbol".to_string()),
        }
    }
    if lengths.len() > hlit + hdist {
        return Err("code lengths overflow".to_string());
    }
    Ok((
        Huffman::from_lengths(&lengths[..hlit])?,
        Huffman::from_lengths(&lengths[hlit..])?,
    ))
}

/// Decode one Huffman block into `out`.
fn inflate_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), String> {
    loop {
        let sym = lit.decode(br)?;
        match sym {
            0..=255 => {
                if out.len() >= MAX_INFLATE {
                    return Err(format!("expanded data too large (>{} bytes)", MAX_INFLATE));
                }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            257..=285 => {
                let idx = (sym - 257) as usize;
                let len = LENGTH_BASE[idx] as usize + br.bits(LENGTH_EXTRA[idx] as u32)? as usize;
                let dsym = dist.decode(br)? as usize;
                if dsym >= 30 {
                    return Err("invalid distance code".to_string());
                }
                let d = DIST_BASE[dsym] as usize + br.bits(DIST_EXTRA[dsym] as u32)? as usize;
                if d > out.len() {
                    return Err("distance exceeds output size".to_string());
                }
                if out.len() + len > MAX_INFLATE {
                    return Err(format!("expanded data too large (>{} bytes)", MAX_INFLATE));
                }
                let start = out.len() - d;
                for k in 0..len {
                    let b = out[start + k];
                    out.push(b);
                }
            }
            _ => return Err("invalid literal/length code".to_string()),
        }
    }
}

/// Inflate a raw DEFLATE stream: the output and the input bytes consumed
/// (rounded up to a byte boundary, for gzip trailers).
fn inflate(data: &[u8]) -> Result<(Vec<u8>, usize), String> {
    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let final_block = br.bits(1)? == 1;
        match br.bits(2)? {
            0 => {
                br.align();
                let len = br.bits(16)? as usize;
                let nlen = br.bits(16)? as usize;
                if len != (!nlen & 0xffff) {
                    return Err("stored block length mismatch".to_string());
                }
                if out.len() + len > MAX_INFLATE {
                    return Err(format!("expanded data too large (>{} bytes)", MAX_INFLATE));
                }
                for _ in 0..len {
                    out.push(br.bits(8)? as u8);
                }
            }
            1 => {
                let (lit, dist) = fixed_tables();
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_block(&mut br, &mut out, &lit, &dist)?;
            }
            _ => return Err("invalid block type".to_string()),
        }
        if out.len() > MAX_INFLATE {
            return Err(format!("expanded data too large (>{} bytes)", MAX_INFLATE));
        }
        if final_block {
            break;
        }
    }
    Ok((out, br.consumed()))
}

// ---------------------------------------------------------------------------
// ZIP container
// ---------------------------------------------------------------------------

const ZIP_LOCAL: u32 = 0x0403_4b50;
const ZIP_CENTRAL: u32 = 0x0201_4b50;
const ZIP_EOCD: u32 = 0x0605_4b50;
/// Version-needed / made-by: 2.0 (deflate supported).
const ZIP_VERSION: u16 = 20;
/// General purpose flag bit 11: entry names are UTF-8.
const ZIP_UTF8: u16 = 0x0800;
/// General purpose flag bit 0: entry is encrypted.
const ZIP_ENCRYPTED: u16 = 0x0001;
/// DOS date for 1980-01-01 (deterministic archives).
const ZIP_DOS_DATE: u16 = 0x0021;

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn rd_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn rd_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Position of the end-of-central-directory record, scanning from the end.
fn find_eocd(b: &[u8]) -> Option<usize> {
    if b.len() < 22 {
        return None;
    }
    let start = b.len().saturating_sub(22 + 0xffff);
    (start..=b.len() - 22).rev().find(|&i| rd_u32(b, i) == ZIP_EOCD)
}

fn b_zip_create(args: &[Value]) -> Result<Value, String> {
    arity("zip_create", args, 2)?;
    let path = need_str("zip_create", &args[0])?;
    let entries = args[1].as_map().ok_or_else(|| {
        format!(
            "zip_create expects a map, got {}",
            args[1].type_name()
        )
    })?;
    let is_dry = crate::capabilities::is_dry_run();
    if !is_dry {
        fs_perm(crate::capabilities::Perm::FsWrite, "zip_create", path.as_str())?;
    }

    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut count: usize = 0;
    let pairs = entries.borrow();
    for (key, val) in pairs.iter() {
        let name = key.as_str().ok_or_else(|| {
            format!(
                "zip_create: entry name must be a string, got {}",
                key.type_name()
            )
        })?;
        if name.is_empty() {
            return Err("zip_create: entry name must not be empty".to_string());
        }
        if name.len() > 0xffff {
            return Err(format!("zip_create: entry name too long ({} bytes)", name.len()));
        }
        let content = val.as_str().ok_or_else(|| {
            format!(
                "zip_create: entry '{}' expects a string value, got {}",
                name.as_str(),
                val.type_name()
            )
        })?;
        let data = content.as_bytes();
        let is_dir = name.ends_with('/');
        let payload: Vec<u8> = if is_dir { Vec::new() } else { deflate(data) };
        let method: u16 = if is_dir { 0 } else { 8 };
        let crc = crc32(data);
        let csize = u32::try_from(payload.len())
            .map_err(|_| "zip_create: entry too large (>4 GiB)".to_string())?;
        let usize_field = u32::try_from(data.len())
            .map_err(|_| "zip_create: entry too large (>4 GiB)".to_string())?;
        let offset = u32::try_from(out.len())
            .map_err(|_| "zip_create: archive too large (>4 GiB)".to_string())?;
        if count >= 0xffff {
            return Err("zip_create: too many entries for a non-zip64 archive".to_string());
        }
        count += 1;

        // Local file header + data.
        push_u32(&mut out, ZIP_LOCAL);
        push_u16(&mut out, ZIP_VERSION);
        push_u16(&mut out, ZIP_UTF8);
        push_u16(&mut out, method);
        push_u16(&mut out, 0); // time
        push_u16(&mut out, ZIP_DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, csize);
        push_u32(&mut out, usize_field);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0); // extra
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&payload);

        // Central directory entry.
        push_u32(&mut central, ZIP_CENTRAL);
        push_u16(&mut central, ZIP_VERSION); // version made by
        push_u16(&mut central, ZIP_VERSION); // version needed
        push_u16(&mut central, ZIP_UTF8);
        push_u16(&mut central, method);
        push_u16(&mut central, 0); // time
        push_u16(&mut central, ZIP_DOS_DATE);
        push_u32(&mut central, crc);
        push_u32(&mut central, csize);
        push_u32(&mut central, usize_field);
        push_u16(&mut central, name.len() as u16);
        push_u16(&mut central, 0); // extra
        push_u16(&mut central, 0); // comment
        push_u16(&mut central, 0); // disk
        push_u16(&mut central, 0); // internal attrs
        push_u32(&mut central, if is_dir { 0x10 } else { 0 }); // external attrs
        push_u32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    drop(pairs);

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "zip_create: archive too large (>4 GiB)".to_string())?;
    out.extend_from_slice(&central);
    push_u32(&mut out, ZIP_EOCD);
    push_u16(&mut out, 0); // this disk
    push_u16(&mut out, 0); // central directory disk
    push_u16(&mut out, count as u16);
    push_u16(&mut out, count as u16);
    push_u32(&mut out, central.len() as u32);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0); // comment

    crate::vm::mem_account(out.len())?;
    if is_dry {
        crate::capabilities::dry_run_zip_create(path.as_str(), out, count)?;
        return Ok(Value::Nil);
    }
    std::fs::write(path.as_str(), &out).map_err(|e| format!("zip_create: {}", e))?;
    Ok(Value::Nil)
}

fn b_zip_extract(args: &[Value]) -> Result<Value, String> {
    arity("zip_extract", args, 1)?;
    let path = need_str("zip_extract", &args[0])?;
    let bytes = if let Some(vfs_bytes) = crate::capabilities::dry_run_zip_extract_vfs(path.as_str()) {
        vfs_bytes
    } else {
        fs_perm(crate::capabilities::Perm::FsRead, "zip_extract", path.as_str())?;
        if let Ok(meta) = std::fs::metadata(path.as_str()) {
            crate::vm::mem_account(meta.len() as usize)?;
        }
        std::fs::read(path.as_str()).map_err(|e| format!("zip_extract: {}", e))?
    };
    let eocd = find_eocd(&bytes)
        .ok_or_else(|| "zip_extract: end of central directory not found".to_string())?;
    let count = rd_u16(&bytes, eocd + 10) as usize;
    let cd_size = rd_u32(&bytes, eocd + 12) as usize;
    let cd_offset = rd_u32(&bytes, eocd + 16) as usize;
    if count == 0xffff || cd_offset == 0xffff_ffff || cd_size == 0xffff_ffff {
        return Err("zip_extract: zip64 archives are not supported".to_string());
    }
    if cd_offset.checked_add(cd_size).map_or(true, |end| end > bytes.len()) {
        return Err("zip_extract: central directory out of range".to_string());
    }

    // Pre-scan central directory to enforce per-entry and aggregate size caps
    // before allocating or inflating any entry data.
    {
        let mut scan = cd_offset;
        let mut declared_total: usize = 0;
        for _ in 0..count {
            if scan + 46 > bytes.len() || rd_u32(&bytes, scan) != ZIP_CENTRAL {
                return Err("zip_extract: bad central directory entry".to_string());
            }
            let usize_field = rd_u32(&bytes, scan + 24) as usize;
            let name_len = rd_u16(&bytes, scan + 28) as usize;
            let extra_len = rd_u16(&bytes, scan + 30) as usize;
            let comment_len = rd_u16(&bytes, scan + 32) as usize;
            let name_end = scan + 46 + name_len + extra_len + comment_len;
            if name_end > bytes.len() {
                return Err("zip_extract: truncated central directory".to_string());
            }
            let name = String::from_utf8_lossy(&bytes[scan + 46..scan + 46 + name_len]);
            scan = name_end;
            if name.ends_with('/') {
                continue;
            }
            if usize_field == 0xffff_ffff {
                return Err(format!("zip_extract: entry '{}' is zip64", name));
            }
            if usize_field > MAX_INFLATE {
                return Err(format!(
                    "zip_extract: entry '{}' expanded size {} exceeds limit ({} bytes)",
                    name, usize_field, MAX_INFLATE
                ));
            }
            declared_total = declared_total
                .checked_add(usize_field)
                .filter(|&t| t <= MAX_TOTAL_INFLATE)
                .ok_or_else(|| {
                    format!(
                        "zip_extract: archive total expanded size exceeds limit ({} bytes)",
                        MAX_TOTAL_INFLATE
                    )
                })?;
        }
    }

    let (out, cell) = map_new();
    let mut pos = cd_offset;
    let mut actual_total: usize = 0;
    for _ in 0..count {
        if pos + 46 > bytes.len() || rd_u32(&bytes, pos) != ZIP_CENTRAL {
            return Err("zip_extract: bad central directory entry".to_string());
        }
        let flags = rd_u16(&bytes, pos + 8);
        let method = rd_u16(&bytes, pos + 10);
        let crc = rd_u32(&bytes, pos + 16);
        let csize = rd_u32(&bytes, pos + 20) as usize;
        let usize_field = rd_u32(&bytes, pos + 24) as usize;
        let name_len = rd_u16(&bytes, pos + 28) as usize;
        let extra_len = rd_u16(&bytes, pos + 30) as usize;
        let comment_len = rd_u16(&bytes, pos + 32) as usize;
        let local = rd_u32(&bytes, pos + 42) as usize;
        let name_end = pos + 46 + name_len + extra_len + comment_len;
        if name_end > bytes.len() {
            return Err("zip_extract: truncated central directory".to_string());
        }
        let name = String::from_utf8_lossy(&bytes[pos + 46..pos + 46 + name_len]).into_owned();
        pos = name_end;
        if name.ends_with('/') {
            continue;
        }
        if flags & ZIP_ENCRYPTED != 0 {
            return Err(format!("zip_extract: entry '{}' is encrypted", name));
        }
        if method != 0 && method != 8 {
            return Err(format!(
                "zip_extract: entry '{}' uses unsupported compression method {}",
                name, method
            ));
        }
        if csize == 0xffff_ffff || usize_field == 0xffff_ffff {
            return Err(format!("zip_extract: entry '{}' is zip64", name));
        }
        if usize_field > MAX_INFLATE {
            return Err(format!(
                "zip_extract: entry '{}' expanded size {} exceeds limit ({} bytes)",
                name, usize_field, MAX_INFLATE
            ));
        }
        if local + 30 > bytes.len() || rd_u32(&bytes, local) != ZIP_LOCAL {
            return Err(format!("zip_extract: bad local header for '{}'", name));
        }
        let l_name = rd_u16(&bytes, local + 26) as usize;
        let l_extra = rd_u16(&bytes, local + 28) as usize;
        let start = local + 30 + l_name + l_extra;
        let end = start
            .checked_add(csize)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| format!("zip_extract: entry '{}' data out of range", name))?;
        let raw = &bytes[start..end];
        let content: Vec<u8> = if method == 0 {
            raw.to_vec()
        } else {
            inflate(raw)
                .map_err(|e| format!("zip_extract: entry '{}': {}", name, e))?
                .0
        };
        actual_total = actual_total
            .checked_add(content.len())
            .filter(|&t| t <= MAX_TOTAL_INFLATE)
            .ok_or_else(|| {
                format!(
                    "zip_extract: archive total expanded size exceeds limit ({} bytes)",
                    MAX_TOTAL_INFLATE
                )
            })?;
        if content.len() != usize_field {
            return Err(format!(
                "zip_extract: entry '{}' size mismatch (expected {}, got {})",
                name,
                usize_field,
                content.len()
            ));
        }
        if crc32(&content) != crc {
            return Err(format!("zip_extract: entry '{}' CRC mismatch", name));
        }
        let text = String::from_utf8_lossy(&content).into_owned();
        crate::vm::mem_account(text.len())?;
        map_set(&cell, str_val(name), str_val(text));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// gzip (RFC 1952)
// ---------------------------------------------------------------------------

/// Binary data as a Nova string: each byte becomes the code point of the same
/// value (U+0000..U+00FF). Nova strings are UTF-8 text, so this is the
/// lossless representation of arbitrary bytes the VM can carry.
fn bytes_to_latin1(data: &[u8]) -> String {
    data.iter().map(|&b| b as char).collect()
}

/// Reverse of [`bytes_to_latin1`]; errors on code points above U+00FF.
fn latin1_to_bytes(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        if cp > 0xff {
            return Err(format!(
                "not a binary-safe byte string (code point U+{:04X} > U+00FF)",
                cp
            ));
        }
        out.push(cp as u8);
    }
    Ok(out)
}

fn gzip_compress_bytes(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff];
    out.extend_from_slice(&deflate(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn gzip_decompress_bytes(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Err("empty input".to_string());
    }
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        if pos + 10 > data.len() || data[pos] != 0x1f || data[pos + 1] != 0x8b {
            return Err(format!("invalid gzip header at byte {}", pos));
        }
        if data[pos + 2] != 8 {
            return Err(format!(
                "unsupported gzip compression method {}",
                data[pos + 2]
            ));
        }
        let flags = data[pos + 3];
        if flags & 0xe0 != 0 {
            return Err("reserved gzip flags set".to_string());
        }
        pos += 10;
        if flags & 0x04 != 0 {
            // FEXTRA
            if pos + 2 > data.len() {
                return Err("truncated gzip header".to_string());
            }
            let xlen = rd_u16(data, pos) as usize;
            pos += 2 + xlen;
        }
        for flag in [0x08u8, 0x10] {
            // FNAME, FCOMMENT: NUL-terminated
            if flags & flag != 0 {
                while pos < data.len() && data[pos] != 0 {
                    pos += 1;
                }
                pos += 1;
            }
        }
        if flags & 0x02 != 0 {
            pos += 2; // FHCRC
        }
        if pos > data.len() {
            return Err("truncated gzip header".to_string());
        }
        if pos >= data.len() {
            return Err("truncated gzip data".to_string());
        }
        let (chunk, used) = inflate(&data[pos..])?;
        let trailer = pos + used;
        if trailer + 8 > data.len() {
            return Err("truncated gzip trailer".to_string());
        }
        let crc = rd_u32(data, trailer);
        let size_field = rd_u32(data, trailer + 4);
        if crc32(&chunk) != crc {
            return Err("gzip CRC mismatch".to_string());
        }
        if chunk.len() as u32 != size_field {
            return Err("gzip length mismatch".to_string());
        }
        out.extend_from_slice(&chunk);
        pos = trailer + 8;
    }
    Ok(out)
}

fn b_gzip_compress(args: &[Value]) -> Result<Value, String> {
    arity("gzip_compress", args, 1)?;
    let s = need_str("gzip_compress", &args[0])?;
    crate::vm::mem_account(s.len())?;
    Ok(str_val(bytes_to_latin1(&gzip_compress_bytes(
        s.as_bytes(),
    ))))
}

fn b_gzip_decompress(args: &[Value]) -> Result<Value, String> {
    arity("gzip_decompress", args, 1)?;
    let s = need_str("gzip_decompress", &args[0])?;
    let raw = latin1_to_bytes(&s).map_err(|e| format!("gzip_decompress: {}", e))?;
    let out = gzip_decompress_bytes(&raw).map_err(|e| format!("gzip_decompress: {}", e))?;
    crate::vm::mem_account(out.len())?;
    Ok(str_val(String::from_utf8_lossy(&out).into_owned()))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::map_get;
    use std::collections::HashSet;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }
    fn rel_of(name: &str) -> u8 {
        names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("builtin '{}' is not registered in names()", name))
            as u8
    }
    fn c(name: &str, args: Vec<Value>) -> Result<Value, String> {
        call(rel_of(name), args)
    }
    fn ok(name: &str, args: Vec<Value>) -> Value {
        match c(name, args) {
            Ok(v) => v,
            Err(e) => panic!("{} unexpectedly failed: {}", name, e),
        }
    }
    fn err(name: &str, args: Vec<Value>) -> String {
        match c(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }
    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }
    fn mget(v: &Value, key: &str) -> Value {
        let m = v.as_map().expect("expected map");
        map_get(&m, &s(key)).unwrap_or_else(|| panic!("map lacks key '{}'", key))
    }
    fn map_of(pairs: &[(&str, &str)]) -> Value {
        let m = Value::map();
        let cell = m.as_map().expect("map");
        for (k, v) in pairs {
            map_set(&cell, s(k), s(v));
        }
        m
    }
    fn entry_names(v: &Value) -> Vec<String> {
        let m = v.as_map().expect("map");
        let out: Vec<String> = m
            .borrow()
            .iter()
            .map(|(k, _)| k.as_str().expect("string key").as_str().to_string())
            .collect();
        out
    }

    fn unhex(hex: &str) -> Vec<u8> {
        let bytes = hex.as_bytes();
        assert_eq!(bytes.len() % 2, 0, "odd hex length");
        (0..bytes.len() / 2)
            .map(|i| {
                let hi = (bytes[2 * i] as char).to_digit(16).expect("hex digit");
                let lo = (bytes[2 * i + 1] as char).to_digit(16).expect("hex digit");
                (hi * 16 + lo) as u8
            })
            .collect()
    }

    /// Unique scratch path per test.
    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "nova-zip-{}-{}-{}.zip",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(
            ns,
            &[
                "zip_create",
                "zip_extract",
                "gzip_compress",
                "gzip_decompress"
            ]
        );
        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate builtin name '{}' at index {}", n, idx);
            assert!(
                d.signature.starts_with(n),
                "signature of {} must start with its name",
                n
            );
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(
                !d.description.contains('\n'),
                "multi-line description for {}",
                n
            );
            assert_eq!(d.category, "archive", "category of {}", n);
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn contract_unknown_ids_and_wrong_arity() {
        assert_eq!(call(4, vec![]).unwrap_err(), "unknown builtin id 4");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown builtin id 255");
        assert_eq!(
            err("zip_create", vec![s("x.zip")]),
            "zip_create expects 2 argument(s)"
        );
        assert_eq!(
            err("zip_extract", vec![]),
            "zip_extract expects 1 argument(s)"
        );
        assert_eq!(
            err("gzip_compress", vec![]),
            "gzip_compress expects 1 argument(s)"
        );
        assert_eq!(
            err("gzip_decompress", vec![]),
            "gzip_decompress expects 1 argument(s)"
        );
        assert_eq!(
            err("zip_create", vec![s("x.zip"), Value::Nil]),
            "zip_create expects a map, got nil"
        );
        assert_eq!(
            err("gzip_compress", vec![Value::Int(1)]),
            "gzip_compress expects a string, got int"
        );
    }

    // ----- crc32 ------------------------------------------------------------

    #[test]
    fn crc32_known_vectors() {
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"hello from powershell\n"), 0x53d0_7232);
        // Matches the private helper in builtins_crypto for the same input.
        assert_eq!(crc32(b"The quick brown fox"), 0xb745_74de);
    }

    // ----- deflate <-> inflate ----------------------------------------------

    fn roundtrip(data: &[u8]) {
        let compressed = deflate(data);
        let (back, _) = inflate(&compressed).expect("inflate");
        assert_eq!(back, data, "roundtrip mismatch for {} bytes", data.len());
    }

    #[test]
    fn deflate_inflate_roundtrips() {
        roundtrip(b"");
        roundtrip(b"a");
        roundtrip(b"ab");
        roundtrip(b"abc");
        roundtrip(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        roundtrip(b"hello hello hello hello hello hello");
        // All byte values, repeated to force matches.
        let all: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
        roundtrip(&all);
        // Longer than the 32 KiB window: matches must respect the window.
        let long: Vec<u8> = (0..100_000u32)
            .map(|i| ((i * 31 + i / 7) % 251) as u8)
            .collect();
        roundtrip(&long);
        // Incompressible-ish (pseudo random) data.
        let mut seed = 0x1234_5678u32;
        let random: Vec<u8> = (0..20_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (seed >> 16) as u8
            })
            .collect();
        roundtrip(&random);
    }

    #[test]
    fn inflate_errors() {
        assert_eq!(
            inflate(b"").unwrap_err(),
            "unexpected end of compressed data"
        );
        // BTYPE = 11 is invalid.
        assert_eq!(inflate(&[0b0000_0111]).unwrap_err(), "invalid block type");
        // Stored block with a bad NLEN.
        let bad_stored = [0b0000_0001u8, 0x02, 0x00, 0x00, 0x00];
        assert_eq!(
            inflate(&bad_stored).unwrap_err(),
            "stored block length mismatch"
        );
        // Truncated stored block.
        let short_stored = [0b0000_0001u8, 0x05, 0x00, 0xfa, 0xff, 0x41];
        assert_eq!(
            inflate(&short_stored).unwrap_err(),
            "unexpected end of compressed data"
        );
    }

    // ----- zip: create/extract roundtrip -------------------------------------

    #[test]
    fn zip_create_extract_roundtrip() {
        let path = temp_path("roundtrip");
        let p = path.to_string_lossy().into_owned();
        let entries = map_of(&[
            ("hello.txt", "hello zip"),
            ("dir/nested.txt", "nested content\nsecond line"),
            ("empty.txt", ""),
            ("unicode.txt", "héllo wörld 日本語"),
        ]);
        assert!(ok("zip_create", vec![s(&p), entries]).is_nil());
        let archive = std::fs::read(&path).expect("archive exists");
        assert_eq!(&archive[..4], b"PK\x03\x04");
        assert_eq!(&archive[archive.len() - 22..archive.len() - 18], b"PK\x05\x06");

        let back = ok("zip_extract", vec![s(&p)]);
        assert_eq!(
            entry_names(&back),
            vec!["hello.txt", "dir/nested.txt", "empty.txt", "unicode.txt"]
        );
        assert_eq!(text(&mget(&back, "hello.txt")), "hello zip");
        assert_eq!(
            text(&mget(&back, "dir/nested.txt")),
            "nested content\nsecond line"
        );
        assert_eq!(text(&mget(&back, "empty.txt")), "");
        assert_eq!(text(&mget(&back, "unicode.txt")), "héllo wörld 日本語");
        let _ = std::fs::remove_file(&path);
    }

    /// PowerShell `Compress-Archive` output (three files, deflated entries).
    const FX_ZIP_DEFLATE: &str = concat!(
        "504b0304140000000800fa5a985d3a4c869925000000220000000e0000007375625c6e6573746564",
        "2e747874cb4b2d2e494d5148cecf2b49cd2bb15228cdcb4cce4f495578367de9b3396b5eac9ac705",
        "00504b0304140000000000fa5a985d00000000000000000000000009000000656d7074792e747874",
        "504b0304140000000800fa5a985d3272d05317000000160000000900000068656c6c6f2e747874cb",
        "48cdc9c957482bcacf5528c82f4f2d2ace000a700100504b01021400140000000800fa5a985d3a4c",
        "869925000000220000000e00000000000000000000000000000000007375625c6e65737465642e74",
        "7874504b01021400140000000000fa5a985d00000000000000000000000009000000000000000000",
        "0000000051000000656d7074792e747874504b01021400140000000800fa5a985d3272d053170000",
        "001600000009000000000000000000000000007800000068656c6c6f2e747874504b050600000000",
        "03000300aa000000b60000000000"
    );

    /// .NET `ZipArchive` output whose deflate stream is one stored block.
    const FX_ZIP_STORED_BLOCK: &str = concat!(
        "504b0304140000000800165b985d6e413db119000000140000000a00000073746f7265642e747874",
        "011400ebff73746f72656420656e74727920636f6e74656e74504b01021400140000000800165b98",
        "5d6e413db119000000140000000a000000000000000000000000000000000073746f7265642e7478",
        "74504b0506000000000100010038000000410000000000"
    );

    /// PowerShell `Compress-Archive` of an 80-line text (dynamic Huffman).
    const FX_ZIP_DYNAMIC: &str = concat!(
        "504b0304140000000800fa5a985daf30e65d2d010000061d0000070000006269672e747874b5d941",
        "52c3300c40d13da7d011906c59054e93260e092431b409a59c9e813bfcb567feee8d6c7999b72a2a",
        "cfb24f553e8fb97f97f3a5dd3619dbb7bc1debc755da57bdfc1f2fddcf5d86f6fa22431d976eafb2",
        "56b9cdfb24c37debd6b997e918c7b5dba46f43bd3e2c7f6d03db096c67b0ed60bb80ed00db27b0fd",
        "04b6f5918c933295a4a9a44d25712aa953499e4afa5412a892428d146ae8ec24851a29d448a1460a",
        "3552a891428d146aa4d0440a4da4d0845e6f49a189149a48a189149a48a189149a48a199149a49a1",
        "99149ad1172829349342332934934233293493429d14eaa45027853a29d4d1251129d449a14e0a75",
        "52a893420b29b490420b29b490420b29b4a07b5c52682185165268218506293448a1410a0d526890",
        "4283141ae8570b293448a1410a3d31427f01504b01021400140000000800fa5a985daf30e65d2d01",
        "0000061d00000700000000000000000000000000000000006269672e747874504b05060000000001",
        "00010035000000520100000000"
    );

    #[test]
    fn zip_extract_powershell_archive() {
        let path = temp_path("ps-deflate");
        std::fs::write(&path, unhex(FX_ZIP_DEFLATE)).expect("write fixture");
        let v = ok("zip_extract", vec![s(&path.to_string_lossy())]);
        assert_eq!(
            entry_names(&v),
            vec!["sub\\nested.txt", "empty.txt", "hello.txt"]
        );
        assert_eq!(
            text(&mget(&v, "sub\\nested.txt")),
            "nested content: unicode 日本語\n"
        );
        assert_eq!(text(&mget(&v, "empty.txt")), "");
        assert_eq!(text(&mget(&v, "hello.txt")), "hello from powershell\n");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn zip_extract_dotnet_stored_block() {
        let path = temp_path("dotnet-stored");
        std::fs::write(&path, unhex(FX_ZIP_STORED_BLOCK)).expect("write fixture");
        let v = ok("zip_extract", vec![s(&path.to_string_lossy())]);
        assert_eq!(entry_names(&v), vec!["stored.txt"]);
        assert_eq!(text(&mget(&v, "stored.txt")), "stored entry content");
        let _ = std::fs::remove_file(&path);
    }

    /// Hand-built ZIP with a true method-0 (stored) entry, no extra field.
    fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let crc = crc32(data);
        // Local file header + stored data.
        push_u32(&mut out, ZIP_LOCAL);
        push_u16(&mut out, ZIP_VERSION);
        push_u16(&mut out, 0); // flags: ASCII name, no descriptor
        push_u16(&mut out, 0); // method: stored
        push_u16(&mut out, 0); // time
        push_u16(&mut out, ZIP_DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, data.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0); // extra
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        // Central directory entry.
        let cd_offset = out.len();
        push_u32(&mut out, ZIP_CENTRAL);
        push_u16(&mut out, ZIP_VERSION); // version made by
        push_u16(&mut out, ZIP_VERSION); // version needed
        push_u16(&mut out, 0); // flags
        push_u16(&mut out, 0); // method: stored
        push_u16(&mut out, 0); // time
        push_u16(&mut out, ZIP_DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, data.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0); // extra
        push_u16(&mut out, 0); // comment
        push_u16(&mut out, 0); // disk
        push_u16(&mut out, 0); // internal attrs
        push_u32(&mut out, 0); // external attrs
        push_u32(&mut out, 0); // local offset
        out.extend_from_slice(name.as_bytes());
        let cd_size = out.len() - cd_offset;
        push_u32(&mut out, ZIP_EOCD);
        push_u16(&mut out, 0);
        push_u16(&mut out, 0);
        push_u16(&mut out, 1);
        push_u16(&mut out, 1);
        push_u32(&mut out, cd_size as u32);
        push_u32(&mut out, cd_offset as u32);
        push_u16(&mut out, 0);
        out
    }

    #[test]
    fn zip_extract_method_zero_entry() {
        let path = temp_path("stored-method");
        std::fs::write(&path, stored_zip("plain.bin", b"stored, not deflated")).expect("write");
        let v = ok("zip_extract", vec![s(&path.to_string_lossy())]);
        assert_eq!(entry_names(&v), vec!["plain.bin"]);
        assert_eq!(text(&mget(&v, "plain.bin")), "stored, not deflated");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn zip_extract_dynamic_huffman_archive() {
        let path = temp_path("ps-dynamic");
        std::fs::write(&path, unhex(FX_ZIP_DYNAMIC)).expect("write fixture");
        let v = ok("zip_extract", vec![s(&path.to_string_lossy())]);
        assert_eq!(entry_names(&v), vec!["big.txt"]);
        let expected: Vec<String> = (1..=80)
            .map(|i| {
                format!(
                    "line {} : the quick brown fox jumps over the lazy dog; deflate me with dynamic huffman codes",
                    i
                )
            })
            .collect();
        assert_eq!(text(&mget(&v, "big.txt")), expected.join("\n"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn zip_create_directory_entry_and_extract_skips_it() {
        let path = temp_path("dir-entry");
        let p = path.to_string_lossy().into_owned();
        let entries = map_of(&[("folder/", ""), ("folder/a.txt", "a")]);
        ok("zip_create", vec![s(&p), entries]);
        let central = std::fs::read(&path).expect("archive");
        // Two central directory records: a directory entry and a file.
        let text = String::from_utf8_lossy(&central);
        assert!(text.contains("folder/"));
        let back = ok("zip_extract", vec![s(&p)]);
        assert_eq!(entry_names(&back), vec!["folder/a.txt"]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn zip_errors() {
        let missing = temp_path("missing");
        let e = err("zip_extract", vec![s(&missing.to_string_lossy())]);
        assert!(e.starts_with("zip_extract: "), "{}", e);

        let bad = temp_path("not-a-zip");
        std::fs::write(&bad, b"this is not a zip archive at all, definitely not").expect("write");
        assert_eq!(
            err("zip_extract", vec![s(&bad.to_string_lossy())]),
            "zip_extract: end of central directory not found"
        );

        // A truncated archive: EOCD present but the central directory is not.
        let mut truncated = unhex(FX_ZIP_STORED_BLOCK);
        truncated.truncate(truncated.len() - 30);
        std::fs::write(&bad, &truncated).expect("write");
        let e = err("zip_extract", vec![s(&bad.to_string_lossy())]);
        assert!(e.starts_with("zip_extract: "), "{}", e);

        // Entry with a corrupted payload: CRC must fail.
        let mut corrupt = unhex(FX_ZIP_STORED_BLOCK);
        let name_len = rd_u16(&corrupt, 26) as usize;
        let extra_len = rd_u16(&corrupt, 28) as usize;
        let csize = rd_u32(&corrupt, 18) as usize;
        let last = 30 + name_len + extra_len + csize - 1;
        corrupt[last] ^= 0xff;
        std::fs::write(&bad, &corrupt).expect("write");
        let e = err("zip_extract", vec![s(&bad.to_string_lossy())]);
        assert!(e.contains("CRC mismatch"), "{}", e);

        let _ = std::fs::remove_file(&bad);
        assert_eq!(
            err("zip_create", vec![s(&missing.to_string_lossy()), Value::Nil]),
            "zip_create expects a map, got nil"
        );
    }

    // ----- gzip -------------------------------------------------------------

    #[test]
    fn gzip_roundtrip() {
        let mut cases: Vec<String> = vec![
            String::new(),
            "a".to_string(),
            "hello gzip".to_string(),
            "héllo wörld 日本語 - repeated repeated repeated repeated".to_string(),
        ];
        cases.push("line\n".repeat(1000));
        for input in cases {
            let packed = ok("gzip_compress", vec![s(&input)]);
            let raw = packed.as_str().expect("string");
            let magic: Vec<char> = raw.chars().take(2).collect();
            assert_eq!(magic, vec!['\u{1f}', '\u{8b}'], "gzip magic missing");
            let back = ok("gzip_decompress", vec![packed]);
            assert_eq!(text(&back), input);
        }
    }

    /// .NET `GZipStream` output.
    const FX_GZIP: &str = concat!(
        "1f8b0800000000000400cb48cdc9c95748afca2c50482bcacf55d0f3730d51d05578367de9b3396b",
        "5eac9a070051e042bc20000000"
    );

    #[test]
    fn gzip_decompress_dotnet_stream() {
        let raw = unhex(FX_GZIP);
        // Real gzip bytes go through the internal decoder...
        let decoded = gzip_decompress_bytes(&raw).expect("gzip");
        assert_eq!(
            String::from_utf8(decoded).expect("utf8"),
            "hello gzip from .NET - 日本語"
        );
        // ...and through the builtin via the binary-safe string mapping.
        let as_string = bytes_to_latin1(&raw);
        let back = ok("gzip_decompress", vec![s(&as_string)]);
        assert_eq!(text(&back), "hello gzip from .NET - 日本語");
    }

    #[test]
    fn gzip_errors() {
        assert_eq!(
            err("gzip_decompress", vec![s("")]),
            "gzip_decompress: empty input"
        );
        assert_eq!(
            err("gzip_decompress", vec![s("not gzip")]),
            "gzip_decompress: invalid gzip header at byte 0"
        );
        // A non-Latin-1 code point is not a byte string.
        let e = err("gzip_decompress", vec![s("日本語")]);
        assert!(e.starts_with("gzip_decompress: not a binary-safe"), "{}", e);

        // Corrupt the CRC in a valid stream.
        let mut raw = unhex(FX_GZIP);
        let crc_at = raw.len() - 8;
        raw[crc_at] ^= 0xff;
        assert_eq!(
            gzip_decompress_bytes(&raw).unwrap_err(),
            "gzip CRC mismatch"
        );
        // Truncated trailer.
        let mut raw = unhex(FX_GZIP);
        raw.truncate(raw.len() - 4);
        assert_eq!(
            gzip_decompress_bytes(&raw).unwrap_err(),
            "truncated gzip trailer"
        );
        // Truncated deflate data.
        let mut raw = unhex(FX_GZIP);
        raw.truncate(12);
        assert_eq!(
            gzip_decompress_bytes(&raw).unwrap_err(),
            "unexpected end of compressed data"
        );
        // Trailing garbage after a valid member.
        let mut raw = unhex(FX_GZIP);
        raw.extend_from_slice(b"garbage");
        assert_eq!(
            gzip_decompress_bytes(&raw).unwrap_err(),
            "invalid gzip header at byte 53"
        );
    }
}

