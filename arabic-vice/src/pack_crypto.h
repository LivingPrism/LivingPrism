#pragma once
// ArabicVice - Self-Contained Pure C++20 Cryptography for AVPK v2 Authenticated Encrypted Packs
// Implements:
//   - FIPS 180-4 SHA-256
//   - RFC 2104 HMAC-SHA256
//   - RFC 8439 ChaCha20 (256-bit key, 96-bit nonce, 32-bit block counter)
//   - Constant-time MAC verification & SecureZeroMemory key/plaintext wiping
// Zero external libraries, zero WinCrypt/BCrypt DLL imports (KERNEL32.dll only).
#include <cstddef>
#include <cstdint>
#include <string_view>

namespace av::crypto {

// Securely wipes sensitive memory via Win32 SecureZeroMemory (cannot be optimized away).
void secureZero(void* ptr, size_t len) noexcept;

// Constant-time equality comparison (returns true iff all len bytes match).
bool constantTimeEqual(const uint8_t* a, const uint8_t* b, size_t len) noexcept;

// ---- FIPS 180-4 SHA-256 -----------------------------------------------------------------------
class Sha256 {
public:
    Sha256() noexcept;
    ~Sha256() noexcept;

    Sha256(const Sha256&) = delete;
    Sha256& operator=(const Sha256&) = delete;

    void init() noexcept;
    void update(const void* data, size_t len) noexcept;
    void final(uint8_t outDigest[32]) noexcept;

private:
    void compress(const uint8_t block[64]) noexcept;

    uint32_t h_[8]{};
    uint8_t  buf_[64]{};
    size_t   bufLen_     = 0u;
    uint64_t totalBytes_ = 0ull;
};

void sha256(const void* data, size_t len, uint8_t outDigest[32]) noexcept;

// ---- RFC 2104 HMAC-SHA256 ---------------------------------------------------------------------
class HmacSha256 {
public:
    HmacSha256() noexcept = default;
    ~HmacSha256() noexcept;

    HmacSha256(const HmacSha256&) = delete;
    HmacSha256& operator=(const HmacSha256&) = delete;

    void init(const uint8_t* key, size_t keyLen) noexcept;
    void update(const void* data, size_t len) noexcept;
    void final(uint8_t outMac[32]) noexcept;

private:
    Sha256  inner_;
    uint8_t oKeyPad_[64]{};
};

void hmacSha256(const uint8_t* key, size_t keyLen,
                const void* data, size_t dataLen,
                uint8_t outMac[32]) noexcept;

// ---- RFC 8439 ChaCha20 ------------------------------------------------------------------------
void chacha20Block(const uint8_t key[32], uint32_t counter,
                   const uint8_t nonce[12], uint8_t outBlock[64]) noexcept;

void chacha20Xor(const uint8_t key[32], uint32_t initialCounter,
                 const uint8_t nonce[12], uint8_t* data, size_t len) noexcept;

// Random-access ChaCha20 decryption/encryption of an arbitrary byte slice starting at
// streamByteOffset within a stream encrypted starting at baseCounter (0 allocations, O(len/64) blocks).
void chacha20XorAtOffset(const uint8_t key[32], uint32_t baseCounter,
                         const uint8_t nonce[12], size_t streamByteOffset,
                         const uint8_t* src, uint8_t* dst, size_t len) noexcept;

// ---- AVPK v2 Key Derivation & Fresh Nonce Generation ------------------------------------------
struct Avpk2Keys {
    uint8_t encKey[32]{};
    uint8_t macKey[32]{};

    Avpk2Keys() noexcept = default;
    ~Avpk2Keys() noexcept {
        secureZero(encKey, sizeof(encKey));
        secureZero(macKey, sizeof(macKey));
    }

    Avpk2Keys(const Avpk2Keys&) = delete;
    Avpk2Keys& operator=(const Avpk2Keys&) = delete;
};

// Derives domain-separated ChaCha20 encryption key + HMAC-SHA256 key from split/obfuscated
// compile-time shards mixed with "LivingPrism::AVPK2::2026" and brandTag ("By LivingPrism").
void deriveAvpk2Keys(std::string_view brandTag, Avpk2Keys& outKeys) noexcept;

// Generates a unique 96-bit nonce per build using QPC + TickCount64 + PID/TID + RDTSC + atomic seq
// + SHA-256 digest of payload (zero bcrypt.dll dependency).
void generateFreshNonce12(const void* payload, size_t payloadLen, uint8_t outNonce[12]) noexcept;

// ---- LivingPrism Host Challenge-Response Binding (Optional per-pack via kFlagHostBound) -------
// C ABI exported by LivingPrism host ("livingprism_pack_handshake"):
//   Computes outMac32 = HMAC-SHA256(hostBindKey, nonce16). Returns non-zero on success, 0 on failure.
using HostHandshakeFn = uint32_t (__cdecl*)(const uint8_t nonce16[16], uint8_t outMac32[32]);

// Computes the expected HMAC-SHA256 challenge response for nonce16 (used by LivingPrism host & tests).
uint32_t __cdecl computeHostHandshakeResponse(const uint8_t nonce16[16], uint8_t outMac32[32]) noexcept;

// Executes a fresh 16-byte challenge-response against fn (SEH-guarded + constant-time MAC verify).
bool verifyHostHandshakeFn(HostHandshakeFn fn) noexcept;

// Resolves "livingprism_pack_handshake" from hostModule (or host EXE / LivingPrism.dll if nullptr)
// and verifies a fresh 16-byte cryptographic challenge-response. Fail-closed when requireHostBinding=true.
bool verifyHostBinding(void* hostModuleHandle, bool requireHostBinding) noexcept;

}  // namespace av::crypto
