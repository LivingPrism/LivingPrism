// ArabicVice - Self-Contained Pure C++20 Cryptography for AVPK v2 Authenticated Encrypted Packs
#include "pack_crypto.h"

#include <windows.h>
#include <intrin.h>

#include <atomic>
#include <cstring>

namespace av::crypto {
namespace {

inline uint32_t rotr32(uint32_t x, unsigned n) noexcept {
    return (x >> n) | (x << (32u - n));
}

inline uint32_t rotl32(uint32_t x, unsigned n) noexcept {
    return (x << n) | (x >> (32u - n));
}

inline uint32_t loadBe32(const uint8_t* p) noexcept {
    return (static_cast<uint32_t>(p[0]) << 24) |
           (static_cast<uint32_t>(p[1]) << 16) |
           (static_cast<uint32_t>(p[2]) << 8)  |
           static_cast<uint32_t>(p[3]);
}

inline void storeBe32(uint8_t* p, uint32_t v) noexcept {
    p[0] = static_cast<uint8_t>((v >> 24) & 0xFFu);
    p[1] = static_cast<uint8_t>((v >> 16) & 0xFFu);
    p[2] = static_cast<uint8_t>((v >> 8)  & 0xFFu);
    p[3] = static_cast<uint8_t>(v & 0xFFu);
}

inline void storeBe64(uint8_t* p, uint64_t v) noexcept {
    p[0] = static_cast<uint8_t>((v >> 56) & 0xFFu);
    p[1] = static_cast<uint8_t>((v >> 48) & 0xFFu);
    p[2] = static_cast<uint8_t>((v >> 40) & 0xFFu);
    p[3] = static_cast<uint8_t>((v >> 32) & 0xFFu);
    p[4] = static_cast<uint8_t>((v >> 24) & 0xFFu);
    p[5] = static_cast<uint8_t>((v >> 16) & 0xFFu);
    p[6] = static_cast<uint8_t>((v >> 8)  & 0xFFu);
    p[7] = static_cast<uint8_t>(v & 0xFFu);
}

inline uint32_t loadLe32(const uint8_t* p) noexcept {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8)  |
           (static_cast<uint32_t>(p[2]) << 16) |
           (static_cast<uint32_t>(p[3]) << 24);
}

inline void storeLe32(uint8_t* p, uint32_t v) noexcept {
    p[0] = static_cast<uint8_t>(v & 0xFFu);
    p[1] = static_cast<uint8_t>((v >> 8)  & 0xFFu);
    p[2] = static_cast<uint8_t>((v >> 16) & 0xFFu);
    p[3] = static_cast<uint8_t>((v >> 24) & 0xFFu);
}

// FIPS 180-4 SHA-256 round constants
constexpr uint32_t kSha256K[64] = {
    0x428A2F98u, 0x71374491u, 0xB5C0FBCFu, 0xE9B5DBA5u, 0x3956C25Bu, 0x59F111F1u, 0x923F82A4u, 0xAB1C5ED5u,
    0xD807AA98u, 0x12835B01u, 0x243185BEu, 0x550C7DC3u, 0x72BE5D74u, 0x80DEB1FEu, 0x9BDC06A7u, 0xC19BF174u,
    0xE49B69C1u, 0xEFBE4786u, 0x0FC19DC6u, 0x240CA1CCu, 0x2DE92C6Fu, 0x4A7484AAu, 0x5CB0A9DCu, 0x76F988DAu,
    0x983E5152u, 0xA831C66Du, 0xB00327C8u, 0xBF597FC7u, 0xC6E00BF3u, 0xD5A79147u, 0x06CA6351u, 0x14292967u,
    0x27B70A85u, 0x2E1B2138u, 0x4D2C6DFCu, 0x53380D13u, 0x650A7354u, 0x766A0ABBu, 0x81C2C92Eu, 0x92722C85u,
    0xA2BFE8A1u, 0xA81A664Bu, 0xC24B8B70u, 0xC76C51A3u, 0xD192E819u, 0xD6990624u, 0xF40E3585u, 0x106AA070u,
    0x19A4C116u, 0x1E376C08u, 0x2748774Cu, 0x34B0BCB5u, 0x391C0CB3u, 0x4ED8AA4Au, 0x5B9CCA4Fu, 0x682E6FF3u,
    0x748F82EEu, 0x78A5636Fu, 0x84C87814u, 0x8CC70208u, 0x90BEFFFAu, 0xA4506CEBu, 0xBEF9A3F7u, 0xC67178F2u,
};

inline void chachaQuarterRound(uint32_t& a, uint32_t& b, uint32_t& c, uint32_t& d) noexcept {
    a += b; d ^= a; d = rotl32(d, 16u);
    c += d; b ^= c; b = rotl32(b, 12u);
    a += b; d ^= a; d = rotl32(d, 8u);
    c += d; b ^= c; b = rotl32(b, 7u);
}

// Split obfuscated compile-time shards (no single contiguous raw key in .rdata).
constexpr uint8_t kShardA[16] = {
    0x9Du, 0x41u, 0xE7u, 0x1Cu, 0x53u, 0xA8u, 0x2Fu, 0xD6u,
    0x74u, 0x0Bu, 0xC2u, 0x89u, 0x65u, 0xF0u, 0x3Eu, 0xB4u,
};
constexpr uint8_t kShardB[16] = {
    0x2Au, 0xF7u, 0x68u, 0x91u, 0xCEu, 0x04u, 0x5Du, 0xB3u,
    0xE1u, 0x39u, 0x7Cu, 0x42u, 0xA6u, 0x18u, 0xD5u, 0x8Fu,
};
constexpr uint8_t kShardC[16] = {
    0x61u, 0xBCu, 0x09u, 0xD4u, 0x7Fu, 0x28u, 0xE3u, 0x56u,
    0x1Au, 0x95u, 0x4Eu, 0xC7u, 0x32u, 0x8Du, 0xF9u, 0x0Cu,
};
constexpr uint8_t kShardD[16] = {
    0xD8u, 0x13u, 0xA4u, 0x6Fu, 0x90u, 0x5Bu, 0x27u, 0xECu,
    0x83u, 0x46u, 0xF1u, 0x0Du, 0xC9u, 0x72u, 0x3Au, 0xE5u,
};

inline uint8_t unmaskShardByte(uint8_t raw, uint8_t salt, size_t idx) noexcept {
    const uint8_t m = static_cast<uint8_t>((salt ^ static_cast<uint8_t>(idx * 37u + 0x5Au)) & 0xFFu);
    const uint8_t x = static_cast<uint8_t>(raw ^ m);
    return static_cast<uint8_t>((x >> 3) | (x << 5));
}

std::atomic<uint64_t> g_nonceSeq{1ull};

}  // namespace

void secureZero(void* ptr, size_t len) noexcept {
    if (ptr && len > 0u) {
        SecureZeroMemory(ptr, len);
    }
}

bool constantTimeEqual(const uint8_t* a, const uint8_t* b, size_t len) noexcept {
    if (!a || !b) return false;
    volatile uint8_t diff = 0u;
    for (size_t i = 0u; i < len; ++i) {
        diff = static_cast<uint8_t>(diff | static_cast<uint8_t>(a[i] ^ b[i]));
    }
    return diff == 0u;
}

// ---- FIPS 180-4 SHA-256 -----------------------------------------------------------------------
Sha256::Sha256() noexcept {
    init();
}

Sha256::~Sha256() noexcept {
    secureZero(h_, sizeof(h_));
    secureZero(buf_, sizeof(buf_));
    bufLen_     = 0u;
    totalBytes_ = 0ull;
}

void Sha256::init() noexcept {
    h_[0] = 0x6A09E667u;
    h_[1] = 0xBB67AE85u;
    h_[2] = 0x3C6EF372u;
    h_[3] = 0xA54FF53Au;
    h_[4] = 0x510E527Fu;
    h_[5] = 0x9B05688Cu;
    h_[6] = 0x1F83D9ABu;
    h_[7] = 0x5BE0CD19u;
    bufLen_     = 0u;
    totalBytes_ = 0ull;
}

void Sha256::compress(const uint8_t block[64]) noexcept {
    uint32_t w[64];
    for (int i = 0; i < 16; ++i) {
        w[i] = loadBe32(block + static_cast<size_t>(i) * 4u);
    }
    for (int i = 16; i < 64; ++i) {
        const uint32_t s0 = rotr32(w[i - 15], 7u) ^ rotr32(w[i - 15], 18u) ^ (w[i - 15] >> 3);
        const uint32_t s1 = rotr32(w[i - 2], 17u) ^ rotr32(w[i - 2], 19u) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }

    uint32_t a = h_[0];
    uint32_t b = h_[1];
    uint32_t c = h_[2];
    uint32_t d = h_[3];
    uint32_t e = h_[4];
    uint32_t f = h_[5];
    uint32_t g = h_[6];
    uint32_t h = h_[7];

    for (int i = 0; i < 64; ++i) {
        const uint32_t s1    = rotr32(e, 6u) ^ rotr32(e, 11u) ^ rotr32(e, 25u);
        const uint32_t ch    = (e & f) ^ ((~e) & g);
        const uint32_t temp1 = h + s1 + ch + kSha256K[i] + w[i];
        const uint32_t s0    = rotr32(a, 2u) ^ rotr32(a, 13u) ^ rotr32(a, 22u);
        const uint32_t maj   = (a & b) ^ (a & c) ^ (b & c);
        const uint32_t temp2 = s0 + maj;

        h = g;
        g = f;
        f = e;
        e = d + temp1;
        d = c;
        c = b;
        b = a;
        a = temp1 + temp2;
    }

    h_[0] += a;
    h_[1] += b;
    h_[2] += c;
    h_[3] += d;
    h_[4] += e;
    h_[5] += f;
    h_[6] += g;
    h_[7] += h;

    secureZero(w, sizeof(w));
}

void Sha256::update(const void* data, size_t len) noexcept {
    if (!data || len == 0u) return;
    const auto* p = static_cast<const uint8_t*>(data);
    totalBytes_ += static_cast<uint64_t>(len);

    if (bufLen_ > 0u) {
        const size_t take = (64u - bufLen_ < len) ? (64u - bufLen_) : len;
        std::memcpy(buf_ + bufLen_, p, take);
        bufLen_ += take;
        p       += take;
        len     -= take;
        if (bufLen_ == 64u) {
            compress(buf_);
            bufLen_ = 0u;
        }
    }
    while (len >= 64u) {
        compress(p);
        p   += 64u;
        len -= 64u;
    }
    if (len > 0u) {
        std::memcpy(buf_, p, len);
        bufLen_ = len;
    }
}

void Sha256::final(uint8_t outDigest[32]) noexcept {
    const uint64_t bitLen = totalBytes_ * 8ull;
    buf_[bufLen_++] = 0x80u;
    if (bufLen_ > 56u) {
        std::memset(buf_ + bufLen_, 0, 64u - bufLen_);
        compress(buf_);
        bufLen_ = 0u;
    }
    std::memset(buf_ + bufLen_, 0, 56u - bufLen_);
    storeBe64(buf_ + 56u, bitLen);
    compress(buf_);

    for (int i = 0; i < 8; ++i) {
        storeBe32(outDigest + static_cast<size_t>(i) * 4u, h_[i]);
    }
    secureZero(h_, sizeof(h_));
    secureZero(buf_, sizeof(buf_));
    bufLen_     = 0u;
    totalBytes_ = 0ull;
}

void sha256(const void* data, size_t len, uint8_t outDigest[32]) noexcept {
    Sha256 ctx;
    ctx.update(data, len);
    ctx.final(outDigest);
}

// ---- RFC 2104 HMAC-SHA256 ---------------------------------------------------------------------
HmacSha256::~HmacSha256() noexcept {
    secureZero(oKeyPad_, sizeof(oKeyPad_));
}

void HmacSha256::init(const uint8_t* key, size_t keyLen) noexcept {
    uint8_t keyBlock[64]{};
    if (key && keyLen > 0u) {
        if (keyLen > 64u) {
            sha256(key, keyLen, keyBlock);
        } else {
            std::memcpy(keyBlock, key, keyLen);
        }
    }

    uint8_t iKeyPad[64];
    for (size_t i = 0u; i < 64u; ++i) {
        iKeyPad[i]  = static_cast<uint8_t>(keyBlock[i] ^ 0x36u);
        oKeyPad_[i] = static_cast<uint8_t>(keyBlock[i] ^ 0x5Cu);
    }

    inner_.init();
    inner_.update(iKeyPad, sizeof(iKeyPad));

    secureZero(keyBlock, sizeof(keyBlock));
    secureZero(iKeyPad, sizeof(iKeyPad));
}

void HmacSha256::update(const void* data, size_t len) noexcept {
    inner_.update(data, len);
}

void HmacSha256::final(uint8_t outMac[32]) noexcept {
    uint8_t innerDigest[32]{};
    inner_.final(innerDigest);

    Sha256 outer;
    outer.update(oKeyPad_, sizeof(oKeyPad_));
    outer.update(innerDigest, sizeof(innerDigest));
    outer.final(outMac);

    secureZero(innerDigest, sizeof(innerDigest));
    secureZero(oKeyPad_, sizeof(oKeyPad_));
}

void hmacSha256(const uint8_t* key, size_t keyLen,
                const void* data, size_t dataLen,
                uint8_t outMac[32]) noexcept {
    HmacSha256 ctx;
    ctx.init(key, keyLen);
    ctx.update(data, dataLen);
    ctx.final(outMac);
}

// ---- RFC 8439 ChaCha20 ------------------------------------------------------------------------
void chacha20Block(const uint8_t key[32], uint32_t counter,
                   const uint8_t nonce[12], uint8_t outBlock[64]) noexcept {
    uint32_t state[16];
    // "expand 32-byte k" in little-endian words
    state[0]  = 0x61707865u;
    state[1]  = 0x3320646Eu;
    state[2]  = 0x79622D32u;
    state[3]  = 0x6B206574u;
    for (int i = 0; i < 8; ++i) {
        state[4 + i] = loadLe32(key + static_cast<size_t>(i) * 4u);
    }
    state[12] = counter;
    state[13] = loadLe32(nonce + 0u);
    state[14] = loadLe32(nonce + 4u);
    state[15] = loadLe32(nonce + 8u);

    uint32_t working[16];
    std::memcpy(working, state, sizeof(state));

    for (int round = 0; round < 10; ++round) {
        // Column rounds
        chachaQuarterRound(working[0], working[4], working[8],  working[12]);
        chachaQuarterRound(working[1], working[5], working[9],  working[13]);
        chachaQuarterRound(working[2], working[6], working[10], working[14]);
        chachaQuarterRound(working[3], working[7], working[11], working[15]);
        // Diagonal rounds
        chachaQuarterRound(working[0], working[5], working[10], working[15]);
        chachaQuarterRound(working[1], working[6], working[11], working[12]);
        chachaQuarterRound(working[2], working[7], working[8],  working[13]);
        chachaQuarterRound(working[3], working[4], working[9],  working[14]);
    }

    for (int i = 0; i < 16; ++i) {
        storeLe32(outBlock + static_cast<size_t>(i) * 4u, working[i] + state[i]);
    }

    secureZero(working, sizeof(working));
    secureZero(state, sizeof(state));
}

void chacha20Xor(const uint8_t key[32], uint32_t initialCounter,
                 const uint8_t nonce[12], uint8_t* data, size_t len) noexcept {
    if (!key || !nonce || !data || len == 0u) return;
    // Defensive RFC 8439 32-bit block-counter wraparound guard.
    const uint64_t numBlocks = (static_cast<uint64_t>(len) + 63ull) >> 6;
    if (numBlocks == 0ull || static_cast<uint64_t>(initialCounter) + (numBlocks - 1ull) > UINT32_MAX) {
        return;
    }
    uint8_t keystream[64]{};
    uint32_t counter = initialCounter;
    size_t off = 0u;
    while (off < len) {
        chacha20Block(key, counter, nonce, keystream);
        const size_t chunk = (len - off < 64u) ? (len - off) : 64u;
        for (size_t i = 0u; i < chunk; ++i) {
            data[off + i] ^= keystream[i];
        }
        off += chunk;
        ++counter;
    }
    secureZero(keystream, sizeof(keystream));
}

void chacha20XorAtOffset(const uint8_t key[32], uint32_t baseCounter,
                         const uint8_t nonce[12], size_t streamByteOffset,
                         const uint8_t* src, uint8_t* dst, size_t len) noexcept {
    if (!key || !nonce || !src || !dst || len == 0u) return;
    if (static_cast<uint64_t>(len) > UINT64_MAX - static_cast<uint64_t>(streamByteOffset)) return;
    // Defensive RFC 8439 32-bit block-counter wraparound guard.
    const uint64_t lastByteOff = static_cast<uint64_t>(streamByteOffset) + static_cast<uint64_t>(len) - 1ull;
    const uint64_t lastBlkIdx  = lastByteOff >> 6;
    if (static_cast<uint64_t>(baseCounter) + lastBlkIdx > UINT32_MAX) {
        return;
    }
    uint8_t keystream[64]{};
    size_t pos = 0u;
    while (pos < len) {
        const size_t absOff   = streamByteOffset + pos;
        const uint32_t blkIdx = static_cast<uint32_t>(absOff >> 6);
        const size_t blkOff   = absOff & 63u;
        chacha20Block(key, baseCounter + blkIdx, nonce, keystream);
        const size_t avail = 64u - blkOff;
        const size_t take  = (len - pos < avail) ? (len - pos) : avail;
        for (size_t i = 0u; i < take; ++i) {
            dst[pos + i] = static_cast<uint8_t>(src[pos + i] ^ keystream[blkOff + i]);
        }
        pos += take;
    }
    secureZero(keystream, sizeof(keystream));
}

// ---- AVPK v2 Key Derivation & Fresh Nonce Generation ------------------------------------------
void deriveAvpk2Keys(std::string_view brandTag, Avpk2Keys& outKeys) noexcept {
    uint8_t sA[16], sB[16], sC[16], sD[16];
    for (size_t i = 0u; i < 16u; ++i) {
        sA[i] = unmaskShardByte(kShardA[i], 0xA3u, i);
        sB[i] = unmaskShardByte(kShardB[i], 0x5Cu, i);
        sC[i] = unmaskShardByte(kShardC[i], 0xC9u, i);
        sD[i] = unmaskShardByte(kShardD[i], 0x36u, i);
    }

    static constexpr char kDomain[] = "LivingPrism::AVPK2::2026";
    uint8_t master[32]{};
    {
        Sha256 kdf;
        kdf.update(sA, sizeof(sA));
        kdf.update(kDomain, sizeof(kDomain) - 1u);
        kdf.update(sB, sizeof(sB));
        kdf.update(brandTag.data(), brandTag.size());
        kdf.update(sC, sizeof(sC));
        kdf.update(sD, sizeof(sD));
        kdf.final(master);
    }

    // Domain-separated independent encryption and MAC keys via HMAC-SHA256(master, label || brandTag).
    static constexpr char kEncLabel[] = "AVPK2::ENC::ChaCha20::";
    static constexpr char kMacLabel[] = "AVPK2::MAC::HmacSha256::";
    {
        HmacSha256 hEnc;
        hEnc.init(master, sizeof(master));
        hEnc.update(kEncLabel, sizeof(kEncLabel) - 1u);
        hEnc.update(brandTag.data(), brandTag.size());
        hEnc.final(outKeys.encKey);

        HmacSha256 hMac;
        hMac.init(master, sizeof(master));
        hMac.update(kMacLabel, sizeof(kMacLabel) - 1u);
        hMac.update(brandTag.data(), brandTag.size());
        hMac.final(outKeys.macKey);
    }

    secureZero(sA, sizeof(sA));
    secureZero(sB, sizeof(sB));
    secureZero(sC, sizeof(sC));
    secureZero(sD, sizeof(sD));
    secureZero(master, sizeof(master));
}

void generateFreshNonce12(const void* payload, size_t payloadLen, uint8_t outNonce[12]) noexcept {
    LARGE_INTEGER qpc{};
    QueryPerformanceCounter(&qpc);
    const uint64_t tick64 = GetTickCount64();
    const uint64_t tsc    = __rdtsc();
    const uint32_t pid    = GetCurrentProcessId();
    const uint32_t tid    = GetCurrentThreadId();
    const uint64_t seq    = g_nonceSeq.fetch_add(1ull, std::memory_order_relaxed);
    const uint64_t stackA = reinterpret_cast<uintptr_t>(&qpc);

    uint8_t payloadDigest[32]{};
    sha256(payload, payloadLen, payloadDigest);

    static constexpr char kNonceDomain[] = "LivingPrism::AVPK2::Nonce::2026";
    uint8_t mixed[32]{};
    {
        Sha256 h;
        h.update(kNonceDomain, sizeof(kNonceDomain) - 1u);
        h.update(&qpc.QuadPart, sizeof(qpc.QuadPart));
        h.update(&tick64, sizeof(tick64));
        h.update(&tsc, sizeof(tsc));
        h.update(&pid, sizeof(pid));
        h.update(&tid, sizeof(tid));
        h.update(&seq, sizeof(seq));
        h.update(&stackA, sizeof(stackA));
        h.update(payloadDigest, sizeof(payloadDigest));
        h.final(mixed);
    }

    std::memcpy(outNonce, mixed, 12u);
    secureZero(payloadDigest, sizeof(payloadDigest));
    secureZero(mixed, sizeof(mixed));
}

namespace {

void deriveHostBindKey(uint8_t outKey[32]) noexcept {
    uint8_t sA[16], sB[16], sC[16], sD[16];
    for (size_t i = 0u; i < 16u; ++i) {
        sA[i] = unmaskShardByte(kShardA[i], 0xA3u, i);
        sB[i] = unmaskShardByte(kShardB[i], 0x5Cu, i);
        sC[i] = unmaskShardByte(kShardC[i], 0xC9u, i);
        sD[i] = unmaskShardByte(kShardD[i], 0x36u, i);
    }

    static constexpr char kHostDomain[] = "LivingPrism::HostBind::AVPK2::2026";
    Sha256 h;
    h.update(kHostDomain, sizeof(kHostDomain) - 1u);
    h.update(sD, sizeof(sD));
    h.update(sB, sizeof(sB));
    h.update(sA, sizeof(sA));
    h.update(sC, sizeof(sC));
    h.final(outKey);

    secureZero(sA, sizeof(sA));
    secureZero(sB, sizeof(sB));
    secureZero(sC, sizeof(sC));
    secureZero(sD, sizeof(sD));
}

__declspec(noinline)
bool invokeHostHandshakeSEH(HostHandshakeFn fn, const uint8_t nonce16[16], uint8_t outMac32[32]) noexcept {
    if (!fn || !nonce16 || !outMac32) return false;
    __try {
        return fn(nonce16, outMac32) != 0u;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

void generateFreshNonce16(uint8_t outNonce16[16]) noexcept {
    LARGE_INTEGER qpc{};
    QueryPerformanceCounter(&qpc);
    const uint64_t tick64 = GetTickCount64();
    const uint64_t tsc    = __rdtsc();
    const uint32_t pid    = GetCurrentProcessId();
    const uint32_t tid    = GetCurrentThreadId();
    const uint64_t seq    = g_nonceSeq.fetch_add(1ull, std::memory_order_relaxed);
    const uint64_t stackA = reinterpret_cast<uintptr_t>(&qpc);

    static constexpr char kChallengeDomain[] = "LivingPrism::HostChallenge16::2026";
    uint8_t mixed[32]{};
    Sha256 h;
    h.update(kChallengeDomain, sizeof(kChallengeDomain) - 1u);
    h.update(&qpc.QuadPart, sizeof(qpc.QuadPart));
    h.update(&tick64, sizeof(tick64));
    h.update(&tsc, sizeof(tsc));
    h.update(&pid, sizeof(pid));
    h.update(&tid, sizeof(tid));
    h.update(&seq, sizeof(seq));
    h.update(&stackA, sizeof(stackA));
    h.final(mixed);

    std::memcpy(outNonce16, mixed, 16u);
    secureZero(mixed, sizeof(mixed));
}

}  // namespace

uint32_t __cdecl computeHostHandshakeResponse(const uint8_t nonce16[16], uint8_t outMac32[32]) noexcept {
    if (!nonce16 || !outMac32) return 0u;
    uint8_t hostKey[32]{};
    deriveHostBindKey(hostKey);
    hmacSha256(hostKey, sizeof(hostKey), nonce16, 16u, outMac32);
    secureZero(hostKey, sizeof(hostKey));
    return 1u;
}

bool verifyHostHandshakeFn(HostHandshakeFn fn) noexcept {
    if (!fn) return false;
    uint8_t nonce16[16]{};
    uint8_t gotMac[32]{};
    uint8_t expMac[32]{};

    generateFreshNonce16(nonce16);
    const bool callOk = invokeHostHandshakeSEH(fn, nonce16, gotMac);
    if (!callOk) {
        secureZero(nonce16, sizeof(nonce16));
        secureZero(gotMac, sizeof(gotMac));
        return false;
    }

    (void)computeHostHandshakeResponse(nonce16, expMac);
    const bool match = constantTimeEqual(gotMac, expMac, sizeof(expMac));

    secureZero(nonce16, sizeof(nonce16));
    secureZero(gotMac, sizeof(gotMac));
    secureZero(expMac, sizeof(expMac));
    return match;
}

bool verifyHostBinding(void* hostModuleHandle, bool requireHostBinding) noexcept {
    if (!requireHostBinding) return true;

    HostHandshakeFn fn = nullptr;
    if (hostModuleHandle) {
        fn = reinterpret_cast<HostHandshakeFn>(
            GetProcAddress(static_cast<HMODULE>(hostModuleHandle), "livingprism_pack_handshake"));
    } else {
        if (HMODULE exeMod = GetModuleHandleW(nullptr)) {
            fn = reinterpret_cast<HostHandshakeFn>(GetProcAddress(exeMod, "livingprism_pack_handshake"));
        }
        if (!fn) {
            if (HMODULE lpMod = GetModuleHandleW(L"LivingPrism.dll")) {
                fn = reinterpret_cast<HostHandshakeFn>(GetProcAddress(lpMod, "livingprism_pack_handshake"));
            }
        }
    }
    if (!fn) return false;
    return verifyHostHandshakeFn(fn);
}

}  // namespace av::crypto
