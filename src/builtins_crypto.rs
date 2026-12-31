//! Nova crypto + random extension builtins (v0.3) — hashes + PRNG.
//!
//! Pure std implementation, zero external crates:
//!   - SHA-256 (FIPS 180-4), SHA-1 (FIPS 180-4), MD5 (RFC 1321)
//!   - CRC-32 (IEEE 802.3), Adler-32 (RFC 1950)
//!   - HMAC-SHA-256 (RFC 2104, 64-byte block)
//!   - deterministic PRNG (splitmix64) with explicit seeding + auto-seed
//!
//! Module contract (parallel to `builtins.rs`, but with its own `rel` index
//! space starting at 0):
//!
//!   pub fn names() -> &'static [&'static str]
//!   pub fn docs()  -> &'static [BuiltinDoc]   // aligned with names()
//!   pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String>
//!
//! Only the frozen `Value` accessor/constructor API is used; no variant
//! pattern matching.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::builtins::BuiltinDoc;
use crate::value::Value;

// ---------------------------------------------------------------------------
// tables
// ---------------------------------------------------------------------------

const NAMES: &[&str] = &[
    "sha256",
    "sha1",
    "md5",
    "crc32",
    "adler32",
    "hmac_sha256",
    "rand_seed",
    "rand_int",
    "rand_float",
    "rand_hex",
    "rand_below",
];

const DOCS: &[BuiltinDoc] = &[
    BuiltinDoc { name: "sha256", signature: "sha256(s) -> string", description: "Lowercase hex SHA-256 digest of string s (FIPS 180-4).", category: "crypto" },
    BuiltinDoc { name: "sha1", signature: "sha1(s) -> string", description: "Lowercase hex SHA-1 digest of string s (FIPS 180-4).", category: "crypto" },
    BuiltinDoc { name: "md5", signature: "md5(s) -> string", description: "Lowercase hex MD5 digest of string s (RFC 1321).", category: "crypto" },
    BuiltinDoc { name: "crc32", signature: "crc32(s) -> int", description: "CRC-32 checksum of the bytes of s using the IEEE 802.3 polynomial, as an int in 0..2^32.", category: "crypto" },
    BuiltinDoc { name: "adler32", signature: "adler32(s) -> int", description: "Adler-32 checksum of the bytes of s (RFC 1950), as a non-negative int.", category: "crypto" },
    BuiltinDoc { name: "hmac_sha256", signature: "hmac_sha256(key, msg) -> string", description: "Lowercase hex HMAC-SHA-256 of msg keyed with key (RFC 2104, 64-byte block size).", category: "crypto" },
    BuiltinDoc { name: "rand_seed", signature: "rand_seed(n) -> nil", description: "Seed the built-in PRNG deterministically from int n; the same seed produces the same sequence.", category: "random" },
    BuiltinDoc { name: "rand_int", signature: "rand_int(lo, hi) -> int", description: "Uniform random int in the inclusive range lo..hi; errors when lo > hi.", category: "random" },
    BuiltinDoc { name: "rand_float", signature: "rand_float() -> float", description: "Uniform random float in the half-open interval [0, 1).", category: "random" },
    BuiltinDoc { name: "rand_hex", signature: "rand_hex(n) -> string", description: "Hex string of 2n characters encoding n random bytes.", category: "random" },
    BuiltinDoc { name: "rand_below", signature: "rand_below(n) -> int", description: "Uniform random int in the half-open range 0..n (n must be an int > 0).", category: "random" },
];

/// Builtin names in dispatch order (`rel` = index).
pub fn names() -> &'static [&'static str] {
    NAMES
}

/// Docs parallel to `names()`.
pub fn docs() -> &'static [BuiltinDoc] {
    DOCS
}

/// Dispatch for crypto/random builtins. `rel` is the 0-based index into
/// [`names()`].
#[allow(dead_code)]
pub fn call(rel: u8, args: Vec<Value>) -> Result<Value, String> {
    call_slice(rel, &args)
}

pub fn call_slice(rel: u8, args: &[Value]) -> Result<Value, String> {
    let name = match NAMES.get(rel as usize) {
        Some(n) => *n,
        None => return Err(format!("unknown crypto builtin id {}", rel)),
    };
    match name {
        "sha256" => b_sha256(&args),
        "sha1" => b_sha1(&args),
        "md5" => b_md5(&args),
        "crc32" => b_crc32(&args),
        "adler32" => b_adler32(&args),
        "hmac_sha256" => b_hmac_sha256(&args),
        "rand_seed" => b_rand_seed(&args),
        "rand_int" => b_rand_int(&args),
        "rand_float" => b_rand_float(&args),
        "rand_hex" => b_rand_hex(&args),
        "rand_below" => b_rand_below(&args),
        _ => Err(format!("unknown crypto builtin id {}", rel)),
    }
}

// ---------------------------------------------------------------------------
// argument helpers
// ---------------------------------------------------------------------------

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

fn need_int(name: &str, v: &Value) -> Result<i64, String> {
    v.as_int()
        .ok_or_else(|| format!("{} expects an int, got {}", name, v.type_name()))
}

fn str_val(s: String) -> Value {
    Value::Str(Rc::new(s))
}

// ---------------------------------------------------------------------------
// hex
// ---------------------------------------------------------------------------

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub(crate) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn b_sha256(args: &[Value]) -> Result<Value, String> {
    arity("sha256", args, 1)?;
    let s = need_str("sha256", &args[0])?;
    Ok(str_val(to_hex(&sha256_bytes(s.as_bytes()))))
}

// ---------------------------------------------------------------------------
// SHA-1 (FIPS 180-4)
// ---------------------------------------------------------------------------

fn sha1_bytes(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn b_sha1(args: &[Value]) -> Result<Value, String> {
    arity("sha1", args, 1)?;
    let s = need_str("sha1", &args[0])?;
    Ok(str_val(to_hex(&sha1_bytes(s.as_bytes()))))
}

// ---------------------------------------------------------------------------
// MD5 (RFC 1321)
// ---------------------------------------------------------------------------

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5_bytes(data: &[u8]) -> [u8; 16] {
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        let mut a = a0;
        let mut b = b0;
        let mut c = c0;
        let mut d = d0;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g])
                .rotate_left(MD5_S[i]);
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum);
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn b_md5(args: &[Value]) -> Result<Value, String> {
    arity("md5", args, 1)?;
    let s = need_str("md5", &args[0])?;
    Ok(str_val(to_hex(&md5_bytes(s.as_bytes()))))
}

// ---------------------------------------------------------------------------
// CRC-32 (IEEE 802.3) + Adler-32 (RFC 1950)
// ---------------------------------------------------------------------------

fn crc32_bytes(data: &[u8]) -> u32 {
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

fn b_crc32(args: &[Value]) -> Result<Value, String> {
    arity("crc32", args, 1)?;
    let s = need_str("crc32", &args[0])?;
    Ok(Value::Int(crc32_bytes(s.as_bytes()) as i64))
}

fn adler32_bytes(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

fn b_adler32(args: &[Value]) -> Result<Value, String> {
    arity("adler32", args, 1)?;
    let s = need_str("adler32", &args[0])?;
    Ok(Value::Int(adler32_bytes(s.as_bytes()) as i64))
}

// ---------------------------------------------------------------------------
// HMAC-SHA-256 (RFC 2104, block size 64)
// ---------------------------------------------------------------------------

fn hmac_sha256_bytes(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = sha256_bytes(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + msg.len());
    for &b in &k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256_bytes(&inner);

    let mut outer = Vec::with_capacity(BLOCK + 32);
    for &b in &k_block {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha256_bytes(&outer)
}

fn b_hmac_sha256(args: &[Value]) -> Result<Value, String> {
    arity("hmac_sha256", args, 2)?;
    let key = need_str("hmac_sha256", &args[0])?;
    let msg = need_str("hmac_sha256", &args[1])?;
    Ok(str_val(to_hex(&hmac_sha256_bytes(
        key.as_bytes(),
        msg.as_bytes(),
    ))))
}

// ---------------------------------------------------------------------------
// PRNG — splitmix64 behind a Mutex, with explicit seeding + SystemTime fallback
// ---------------------------------------------------------------------------

static RNG_STATE: Mutex<u64> = Mutex::new(0);
static RNG_SEEDED: AtomicBool = AtomicBool::new(false);

#[inline]
fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn rng_next_u64() -> u64 {
    let mut state = RNG_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !RNG_SEEDED.load(Ordering::SeqCst) {
        // Auto-seed from the wall clock (nanoseconds since the Unix epoch),
        // then a splitmix mix so the initial word has full entropy spread.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed_1234_5678_9abc);
        *state = nanos ^ 0x9e37_79b9_7f4a_7c15;
        RNG_SEEDED.store(true, Ordering::SeqCst);
    }
    splitmix64_next(&mut state)
}

/// Unbiased integer in `[0, span)` via rejection sampling. `span` must be > 0.
fn rng_below_u64(span: u64) -> u64 {
    debug_assert!(span > 0);
    // Number of values at the tail of the u64 space that would bias modulo.
    let threshold = span.wrapping_neg() % span;
    loop {
        let r = rng_next_u64();
        if r >= threshold {
            return r % span;
        }
    }
}

fn b_rand_seed(args: &[Value]) -> Result<Value, String> {
    arity("rand_seed", args, 1)?;
    let n = need_int("rand_seed", &args[0])?;
    let mut state = RNG_STATE.lock().unwrap_or_else(|e| e.into_inner());
    *state = n as u64;
    RNG_SEEDED.store(true, Ordering::SeqCst);
    Ok(Value::Nil)
}

fn b_rand_int(args: &[Value]) -> Result<Value, String> {
    arity("rand_int", args, 2)?;
    let lo = need_int("rand_int", &args[0])?;
    let hi = need_int("rand_int", &args[1])?;
    if lo > hi {
        return Err("rand_int: empty range".to_string());
    }
    let span128 = (hi as i128) - (lo as i128) + 1;
    if span128 == (1i128 << 64) {
        // Full i64 range: every u64 maps onto a distinct i64.
        return Ok(Value::Int(rng_next_u64() as i64));
    }
    let off = rng_below_u64(span128 as u64);
    Ok(Value::Int(lo.wrapping_add(off as i64)))
}

fn b_rand_float(args: &[Value]) -> Result<Value, String> {
    arity("rand_float", args, 0)?;
    // 53 high bits -> exactly representable f64 in [0, 1).
    let bits = rng_next_u64() >> 11;
    let f = (bits as f64) * (1.0 / ((1u64 << 53) as f64));
    Ok(Value::Float(f))
}

fn b_rand_hex(args: &[Value]) -> Result<Value, String> {
    arity("rand_hex", args, 1)?;
    let n = need_int("rand_hex", &args[0])?;
    if n < 0 {
        return Err(format!("rand_hex expects a non-negative int, got {}", n));
    }
    if n > 16_777_216 {
        return Err(format!(
            "rand_hex: size {} exceeds maximum of 16777216 bytes",
            n
        ));
    }
    let n = n as usize;
    let mut bytes = Vec::with_capacity(n);
    while bytes.len() < n {
        let word = rng_next_u64().to_le_bytes();
        let take = (n - bytes.len()).min(8);
        bytes.extend_from_slice(&word[..take]);
    }
    Ok(str_val(to_hex(&bytes)))
}

fn b_rand_below(args: &[Value]) -> Result<Value, String> {
    arity("rand_below", args, 1)?;
    let n = need_int("rand_below", &args[0])?;
    if n <= 0 {
        return Err(format!("rand_below expects a positive bound, got {}", n));
    }
    Ok(Value::Int(rng_below_u64(n as u64) as i64))
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Serialises every test that touches the process-wide RNG so parallel
    /// `cargo test` threads can never interleave draws.
    static RNG_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    fn call_named(name: &str, args: Vec<Value>) -> Result<Value, String> {
        let rel = names()
            .iter()
            .position(|n| *n == name)
            .unwrap_or_else(|| panic!("crypto builtin '{}' not in names()", name));
        call(rel as u8, args)
    }

    fn ok(name: &str, args: Vec<Value>) -> Value {
        call_named(name, args).unwrap_or_else(|e| panic!("{} failed: {}", name, e))
    }

    fn err(name: &str, args: Vec<Value>) -> String {
        match call_named(name, args) {
            Ok(v) => panic!("{} unexpectedly succeeded with {}", name, v.display()),
            Err(e) => e,
        }
    }

    fn text(v: &Value) -> String {
        v.as_str().expect("expected string").as_str().to_string()
    }

    // ----- contract ---------------------------------------------------------

    #[test]
    fn contract_names_docs_aligned() {
        let ns = names();
        let ds = docs();
        assert_eq!(ns.len(), ds.len(), "names()/docs() length mismatch");
        assert_eq!(ns.len(), 11, "expected 11 crypto/random builtins");
        assert!(ns.len() <= 256, "ids overflow u8");

        let mut seen: HashSet<&str> = HashSet::new();
        for (idx, (&n, d)) in ns.iter().zip(ds.iter()).enumerate() {
            assert_eq!(d.name, n, "docs()[{}].name != names()[{}]", idx, idx);
            assert!(seen.insert(n), "duplicate name '{}' at index {}", n, idx);
            assert!(d.signature.starts_with(n), "signature of {} must start with its name", n);
            assert!(!d.description.is_empty(), "empty description for {}", n);
            assert!(!d.description.contains('\n'), "multi-line description for {}", n);
            assert!(
                d.category == "crypto" || d.category == "random",
                "bad category '{}' for {}",
                d.category,
                n
            );
        }
        assert_eq!(seen.len(), 11);
    }

    #[test]
    fn contract_categories() {
        for n in ["sha256", "sha1", "md5", "crc32", "adler32", "hmac_sha256"] {
            let d = docs().iter().find(|d| d.name == n).unwrap();
            assert_eq!(d.category, "crypto", "category of {}", n);
        }
        for n in ["rand_seed", "rand_int", "rand_float", "rand_hex", "rand_below"] {
            let d = docs().iter().find(|d| d.name == n).unwrap();
            assert_eq!(d.category, "random", "category of {}", n);
        }
    }

    #[test]
    fn contract_unknown_id_and_arity() {
        assert_eq!(call(11, vec![]).unwrap_err(), "unknown crypto builtin id 11");
        assert_eq!(call(255, vec![]).unwrap_err(), "unknown crypto builtin id 255");
        for &n in names() {
            if n == "rand_float" {
                // rand_float takes 0 args, so probe it with one arg instead.
                let e = err(n, vec![Value::Nil]);
                assert_eq!(e, "rand_float expects 0 argument(s)");
                continue;
            }
            let e = err(n, vec![]);
            assert!(e.starts_with(n), "zero-arg error for '{}': {}", n, e);
            assert!(e.contains(" expects "), "error lacks 'expects': {}", e);
        }
        let e = err("sha256", vec![Value::Int(1)]);
        assert_eq!(e, "sha256 expects a string, got int");
        let e = err("rand_seed", vec![s("x")]);
        assert_eq!(e, "rand_seed expects an int, got string");
    }

    // ----- hashes -----------------------------------------------------------

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            text(&ok("sha256", vec![s("")])),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            text(&ok("sha256", vec![s("abc")])),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // NIST two-block message (exercises multi-block padding).
        assert_eq!(
            text(&ok(
                "sha256",
                vec![s("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")]
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn sha1_vectors() {
        assert_eq!(
            text(&ok("sha1", vec![s("")])),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            text(&ok("sha1", vec![s("abc")])),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            text(&ok(
                "sha1",
                vec![s("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")]
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn md5_vectors() {
        assert_eq!(
            text(&ok("md5", vec![s("")])),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
        assert_eq!(
            text(&ok("md5", vec![s("abc")])),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            text(&ok("md5", vec![s("message digest")])),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn crc32_vectors() {
        assert_eq!(ok("crc32", vec![s("123456789")]).as_int(), Some(0xcbf4_3926));
        assert_eq!(ok("crc32", vec![s("")]).as_int(), Some(0));
        // Standard check: "The quick brown fox jumps over the lazy dog" -> 0x414FA339
        assert_eq!(
            ok("crc32", vec![s("The quick brown fox jumps over the lazy dog")]).as_int(),
            Some(0x414f_a339)
        );
    }

    #[test]
    fn adler32_vectors() {
        assert_eq!(ok("adler32", vec![s("Wikipedia")]).as_int(), Some(0x11e6_0398));
        assert_eq!(ok("adler32", vec![s("")]).as_int(), Some(1));
        assert_eq!(ok("adler32", vec![s("abc")]).as_int(), Some(0x024d_0127));
    }

    #[test]
    fn hmac_sha256_vectors() {
        // RFC 4231 test case 2
        assert_eq!(
            text(&ok("hmac_sha256", vec![s("Jefe"), s("what do ya want for nothing?")])),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 test case 1: key = 0x0b * 20, data = "Hi There"
        let key1: String = std::iter::repeat('\u{000b}').take(20).collect();
        assert_eq!(
            text(&ok("hmac_sha256", vec![s(&key1), s("Hi There")])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Long-key path (key longer than the 64-byte block is hashed first).
        // Nova strings are Rust UTF-8 strings, so the RFC 4231 case-6 key is
        // represented as 131 ASCII 'a' bytes (0x61 * 131); the expected digest
        // was computed independently:
        //   python -c "import hmac,hashlib; print(hmac.new(b'a'*131, b'Test Using Larger Than Block-Size Key - Hash Key First', hashlib.sha256).hexdigest())"
        let key6: String = "a".repeat(131);
        assert_eq!(key6.len(), 131, "key must exceed the 64-byte HMAC block");
        assert_eq!(
            text(&ok(
                "hmac_sha256",
                vec![s(&key6), s("Test Using Larger Than Block-Size Key - Hash Key First")]
            )),
            "d021303c2f34bf3ae541b4ec9c672691694c6f71c5c0c55781545a66115b14a7"
        );
    }

    // ----- RNG --------------------------------------------------------------

    #[test]
    fn rand_seed_determinism() {
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let draw5 = |seed: i64| -> Vec<i64> {
            assert!(ok("rand_seed", vec![Value::Int(seed)]).is_nil());
            (0..5)
                .map(|_| ok("rand_int", vec![Value::Int(0), Value::Int(1_000_000)]).as_int().unwrap())
                .collect()
        };
        let a = draw5(42);
        let b = draw5(42);
        let c = draw5(43);
        assert_eq!(a, b, "same seed must repeat the same sequence");
        assert_ne!(a, c, "different seeds must differ");
        assert_eq!(a.len(), 5);

        // Also deterministic over rand_float.
        ok("rand_seed", vec![Value::Int(7)]);
        let f1: Vec<u64> = (0..3).map(|_| ok("rand_float", vec![]).as_float().unwrap().to_bits()).collect();
        ok("rand_seed", vec![Value::Int(7)]);
        let f2: Vec<u64> = (0..3).map(|_| ok("rand_float", vec![]).as_float().unwrap().to_bits()).collect();
        assert_eq!(f1, f2);
    }

    #[test]
    fn rand_int_bounds_and_errors() {
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ok("rand_seed", vec![Value::Int(1234567)]);
        let mut saw_lo = false;
        let mut saw_hi = false;
        for _ in 0..1000 {
            let v = ok("rand_int", vec![Value::Int(-5), Value::Int(5)]).as_int().unwrap();
            assert!((-5..=5).contains(&v), "out of range value {}", v);
            if v == -5 {
                saw_lo = true;
            }
            if v == 5 {
                saw_hi = true;
            }
        }
        assert!(saw_lo && saw_hi, "inclusive endpoints should both appear in 1000 draws");

        // Degenerate range lo == hi always yields lo.
        for _ in 0..10 {
            assert_eq!(ok("rand_int", vec![Value::Int(9), Value::Int(9)]).as_int(), Some(9));
        }
        // Full i64 range does not panic and stays in range by construction.
        let _ = ok("rand_int", vec![Value::Int(i64::MIN), Value::Int(i64::MAX)]);
        // Wide non-power-of-two span.
        for _ in 0..100 {
            let v = ok("rand_int", vec![Value::Int(-1_000_000_000_000), Value::Int(1_000_000_000_000)])
                .as_int()
                .unwrap();
            assert!((-1_000_000_000_000..=1_000_000_000_000).contains(&v));
        }

        let e = err("rand_int", vec![Value::Int(6), Value::Int(5)]);
        assert_eq!(e, "rand_int: empty range");
        let e = err("rand_int", vec![Value::Int(1), s("x")]);
        assert_eq!(e, "rand_int expects an int, got string");
    }

    #[test]
    fn rand_float_unit_interval() {
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ok("rand_seed", vec![Value::Int(99)]);
        for _ in 0..1000 {
            let f = ok("rand_float", vec![]).as_float().expect("float");
            assert!(f.is_finite(), "non-finite rand_float");
            assert!((0.0..1.0).contains(&f), "rand_float {} outside [0,1)", f);
        }
    }

    #[test]
    fn rand_hex_shape_and_errors() {
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ok("rand_seed", vec![Value::Int(2024)]);
        let h = text(&ok("rand_hex", vec![Value::Int(4)]));
        assert_eq!(h.len(), 8, "rand_hex(4) must be 8 hex chars");
        assert!(h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(text(&ok("rand_hex", vec![Value::Int(0)])), "");
        assert_eq!(text(&ok("rand_hex", vec![Value::Int(16)])).len(), 32);
        assert_eq!(text(&ok("rand_hex", vec![Value::Int(9)])).len(), 18);
        // Determinism via seed.
        ok("rand_seed", vec![Value::Int(5)]);
        let x = text(&ok("rand_hex", vec![Value::Int(8)]));
        ok("rand_seed", vec![Value::Int(5)]);
        let y = text(&ok("rand_hex", vec![Value::Int(8)]));
        assert_eq!(x, y);

        let e = err("rand_hex", vec![Value::Int(-1)]);
        assert!(e.starts_with("rand_hex"), "{}", e);
        let e = err("rand_hex", vec![s("4")]);
        assert_eq!(e, "rand_hex expects an int, got string");
    }

    #[test]
    fn rand_below_bounds_and_errors() {
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        ok("rand_seed", vec![Value::Int(77)]);
        for _ in 0..1000 {
            let v = ok("rand_below", vec![Value::Int(10)]).as_int().unwrap();
            assert!((0..10).contains(&v), "rand_below out of range: {}", v);
        }
        for _ in 0..100 {
            let v = ok("rand_below", vec![Value::Int(1)]).as_int().unwrap();
            assert_eq!(v, 0);
        }
        let e = err("rand_below", vec![Value::Int(0)]);
        assert_eq!(e, "rand_below expects a positive bound, got 0");
        let e = err("rand_below", vec![Value::Int(-3)]);
        assert_eq!(e, "rand_below expects a positive bound, got -3");
        let e = err("rand_below", vec![Value::Float(2.5)]);
        assert_eq!(e, "rand_below expects an int, got float");
    }

    #[test]
    fn unseeded_rng_autoseeds_and_works() {
        // Fresh process-wide state may already have been seeded by earlier
        // tests; either way draws must succeed without an explicit seed.
        let _g = RNG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let v = ok("rand_int", vec![Value::Int(0), Value::Int(1000)]).as_int().unwrap();
        assert!((0..=1000).contains(&v));
        let f = ok("rand_float", vec![]).as_float().unwrap();
        assert!((0.0..1.0).contains(&f));
    }
}
