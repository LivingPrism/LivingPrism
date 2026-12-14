//! Exported `livingprism_pack_handshake` host-binding cryptographic responder
//! matching `arabic-vice/src/pack_crypto.cpp:80-101, 480-550`
//! bit-for-bit (`FIPS 180-4 SHA-256` + `RFC 2104 HMAC-SHA256`).
//!
//! Exported from `larp.exe` via `/EXPORT:livingprism_pack_handshake` in
//! `apps/larp/build.rs` so `ArabicVice.dll` can verify it is hosted inside
//! authentic `LivingPrism` / `Larp-EXP` via `GetProcAddress(GetModuleHandleW(NULL), "livingprism_pack_handshake")`.

use std::sync::atomic::{Ordering, compiler_fence};

const SHA256_K: [u32; 64] = [
    0x428A_2F98, 0x7137_4491, 0xB5C0_FBCF, 0xE9B5_DBA5, 0x3956_C25B, 0x59F1_11F1, 0x923F_82A4, 0xAB1C_5ED5,
    0xD807_AA98, 0x1283_5B01, 0x2431_85BE, 0x550C_7DC3, 0x72BE_5D74, 0x80DE_B1FE, 0x9BDC_06A7, 0xC19B_F174,
    0xE49B_69C1, 0xEFBE_4786, 0x0FC1_9DC6, 0x240C_A1CC, 0x2DE9_2C6F, 0x4A74_84AA, 0x5CB0_A9DC, 0x76F9_88DA,
    0x983E_5152, 0xA831_C66D, 0xB003_27C8, 0xBF59_7FC7, 0xC6E0_0BF3, 0xD5A7_9147, 0x06CA_6351, 0x1429_2967,
    0x27B7_0A85, 0x2E1B_2138, 0x4D2C_6DFC, 0x5338_0D13, 0x650A_7354, 0x766A_0ABB, 0x81C2_C92E, 0x9272_2C85,
    0xA2BF_E8A1, 0xA81A_664B, 0xC24B_8B70, 0xC76C_51A3, 0xD192_E819, 0xD699_0624, 0xF40E_3585, 0x106A_A070,
    0x19A4_C116, 0x1E37_6C08, 0x2748_774C, 0x34B0_BCB5, 0x391C_0CB3, 0x4ED8_AA4A, 0x5B9C_CA4F, 0x682E_6FF3,
    0x748F_82EE, 0x78A5_636F, 0x84C8_7814, 0x8CC7_0208, 0x90BE_FFFA, 0xA450_6CEB, 0xBEF9_A3F7, 0xC671_78F2,
];

const SHARD_A: [u8; 16] = [
    0x9D, 0x41, 0xE7, 0x1C, 0x53, 0xA8, 0x2F, 0xD6,
    0x74, 0x0B, 0xC2, 0x89, 0x65, 0xF0, 0x3E, 0xB4,
];
const SHARD_B: [u8; 16] = [
    0x2A, 0xF7, 0x68, 0x91, 0xCE, 0x04, 0x5D, 0xB3,
    0xE1, 0x39, 0x7C, 0x42, 0xA6, 0x18, 0xD5, 0x8F,
];
const SHARD_C: [u8; 16] = [
    0x61, 0xBC, 0x09, 0xD4, 0x7F, 0x28, 0xE3, 0x56,
    0x1A, 0x95, 0x4E, 0xC7, 0x32, 0x8D, 0xF9, 0x0C,
];
const SHARD_D: [u8; 16] = [
    0xD8, 0x13, 0xA4, 0x6F, 0x90, 0x5B, 0x27, 0xEC,
    0x83, 0x46, 0xF1, 0x0D, 0xC9, 0x72, 0x3A, 0xE5,
];

const HOST_DOMAIN: &[u8] = b"LivingPrism::HostBind::AVPK2::2026";

#[inline(always)]
fn unmask_shard_byte(raw: u8, salt: u8, idx: usize) -> u8 {
    let m = salt ^ ((idx as u8).wrapping_mul(37).wrapping_add(0x5A));
    let x = raw ^ m;
    x.rotate_right(3)
}

fn secure_zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned mutable reference to a `u8` in `buf`.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

fn secure_zero_u32s(buf: &mut [u32]) {
    for w in buf.iter_mut() {
        // SAFETY: `w` is a valid, aligned mutable reference to a `u32` in `buf`.
        unsafe { std::ptr::write_volatile(w, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A,
                0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
        secure_zero_u32s(&mut w);
    }

    fn update(&mut self, mut data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.compress(&blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.compress(&blk);
            secure_zero_bytes(&mut blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);

        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        secure_zero_u32s(&mut self.h);
        secure_zero_bytes(&mut self.buf);
        out
    }
}

fn hmac_sha256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let mut inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    let out = outer.finalize();

    secure_zero_bytes(&mut ipad);
    secure_zero_bytes(&mut opad);
    secure_zero_bytes(&mut inner_hash);
    out
}

fn derive_host_bind_key() -> [u8; 32] {
    let mut sa = [0u8; 16];
    let mut sb = [0u8; 16];
    let mut sc = [0u8; 16];
    let mut sd = [0u8; 16];
    for i in 0..16 {
        sa[i] = unmask_shard_byte(SHARD_A[i], 0xA3, i);
        sb[i] = unmask_shard_byte(SHARD_B[i], 0x5C, i);
        sc[i] = unmask_shard_byte(SHARD_C[i], 0xC9, i);
        sd[i] = unmask_shard_byte(SHARD_D[i], 0x36, i);
    }
    let mut h = Sha256::new();
    h.update(HOST_DOMAIN);
    h.update(&sd);
    h.update(&sb);
    h.update(&sa);
    h.update(&sc);
    let key = h.finalize();
    secure_zero_bytes(&mut sa);
    secure_zero_bytes(&mut sb);
    secure_zero_bytes(&mut sc);
    secure_zero_bytes(&mut sd);
    key
}

/// Exported host-binding handshake responder called by `ArabicVice.dll`
/// (`computeHostHandshakeResponse` parity). Returns `1` on success, `0` on null
/// pointers, and wipes key material from stack before returning.
#[unsafe(no_mangle)]
pub extern "C" fn livingprism_pack_handshake(
    nonce16: *const u8,
    out_mac32: *mut u8,
) -> u32 {
    if nonce16.is_null() || out_mac32.is_null() {
        return 0;
    }
    // SAFETY: caller provides valid 16-byte input nonce and 32-byte output buffer.
    let nonce = unsafe { std::slice::from_raw_parts(nonce16, 16) };
    let mut host_key = derive_host_bind_key();
    let mac = hmac_sha256(&host_key, nonce);
    secure_zero_bytes(&mut host_key);
    // SAFETY: caller provides writable 32-byte `out_mac32` buffer.
    unsafe { std::ptr::copy_nonoverlapping(mac.as_ptr(), out_mac32, 32) };
    1
}

/// Keep the exported symbol rooted through Fat-LTO (`lto = "fat"`, `cgu = 1`).
#[used]
static KEEP_LIVINGPRISM_PACK_HANDSHAKE: extern "C" fn(*const u8, *mut u8) -> u32 =
    livingprism_pack_handshake;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn livingprism_pack_handshake_matches_cpp_pack_crypto_bit_for_bit() {
        // Null pointers must return 0 cleanly.
        let mut out = [0u8; 32];
        let nonce: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        assert_eq!(livingprism_pack_handshake(std::ptr::null(), out.as_mut_ptr()), 0);
        assert_eq!(livingprism_pack_handshake(nonce.as_ptr(), std::ptr::null_mut()), 0);

        // Exact reference vector matching `pack_crypto.cpp::computeHostHandshakeResponse`.
        let rc = livingprism_pack_handshake(nonce.as_ptr(), out.as_mut_ptr());
        assert_eq!(rc, 1);
        const EXPECTED_MAC: [u8; 32] = [
            0x4A, 0xD6, 0xF3, 0x95, 0x1A, 0x3E, 0x43, 0xB3,
            0xF4, 0x85, 0xB3, 0x01, 0xFA, 0x46, 0xBF, 0xD5,
            0xEA, 0xD3, 0xCA, 0xE4, 0xBD, 0xD6, 0xAD, 0x93,
            0x6F, 0x73, 0xCC, 0xA3, 0xBF, 0x24, 0x97, 0x46,
        ];
        assert_eq!(out, EXPECTED_MAC);
    }
}
