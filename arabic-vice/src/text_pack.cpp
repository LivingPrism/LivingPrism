// ArabicVice - Zero-FPS O(1) Immutable Arabic Dictionary (TextPack) & Bounded Lock-Free Harvester
#include "text_pack.h"

#include <intrin.h>

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <sstream>
#include <unordered_map>
#include <unordered_set>

#include "pack_crypto.h"

namespace av {
namespace {

static_assert(std::atomic_ref<const char*>::is_always_lock_free);
static_assert(alignof(SyntheticTextEntry) >= std::atomic_ref<const char*>::required_alignment);

inline const char* loadEntryTextAcquire(const SyntheticTextEntry* e) noexcept {
    if (!e) return nullptr;
    return std::atomic_ref<const char*>(const_cast<const char*&>(e->utf8Text)).load(std::memory_order_acquire);
}

// Synthetic ITextEntry vtable callbacks matching GTA VI 1.0.2.1 (0x0375D2A6..0x0375D2BF).
uint64_t __fastcall syntheticStubZero(const void*, uint64_t, uint64_t, uint64_t) noexcept {
    return 0u;
}

uint8_t __fastcall syntheticGetRecord(const SyntheticTextEntry* self, uint32_t /*idx*/, uint8_t* recordOut) noexcept {
    const char* txt = loadEntryTextAcquire(self);
    if (!txt || !recordOut) return 0u;
    *reinterpret_cast<const char**>(recordOut + 0x18) = txt;
    return 1u;
}

const void* const kSyntheticVtable[16] = {
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x00
    reinterpret_cast<const void*>(&syntheticGetRecord),  // +0x08 (verified by CTextDatabase::words_of @ 0x0375D2B3)
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x10
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x18
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x20
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x28
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x30
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x38
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x40
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x48
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x50
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x58
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x60
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x68
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x70
    reinterpret_cast<const void*>(&syntheticStubZero),   // +0x78
};

std::string_view trimView(std::string_view sv) noexcept {
    while (!sv.empty() && (sv.front() == ' ' || sv.front() == '\t' || sv.front() == '\r' || sv.front() == '\n')) {
        sv.remove_prefix(1);
    }
    while (!sv.empty() && (sv.back() == ' ' || sv.back() == '\t' || sv.back() == '\r' || sv.back() == '\n')) {
        sv.remove_suffix(1);
    }
    return sv;
}

bool parseHex64Strict(std::string_view s, uint64_t& out) noexcept {
    if (s.size() < 3 || s[0] != '0' || (s[1] != 'x' && s[1] != 'X')) return false;
    uint64_t v = 0u;
    size_t digits = 0;
    for (size_t i = 2; i < s.size(); ++i) {
        const char c = s[i];
        uint64_t d = 0u;
        if (c >= '0' && c <= '9') d = static_cast<uint64_t>(c - '0');
        else if (c >= 'a' && c <= 'f') d = static_cast<uint64_t>(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') d = static_cast<uint64_t>(c - 'A' + 10);
        else return false;
        if (digits >= 16) return false;
        v = (v << 4) | d;
        ++digits;
    }
    if (digits == 0) return false;
    out = v;
    return true;
}

size_t nextPow2(size_t n) noexcept {
    size_t p = 16;
    while (p < n && p < (size_t{1} << 28)) p <<= 1;
    return p;
}

constexpr uint32_t kPackMagic        = 0x4B505641u;  // "AVPK"
constexpr uint32_t kPackVersionV1    = 1u;
constexpr uint32_t kPackVersionV2    = 2u;
constexpr uint32_t kFlagEncrypted    = 1u << 0;
constexpr uint32_t kFlagHostBound    = 1u << 1;
constexpr uint32_t kArenaBaseCounter = 0x10000000u;  // Disjoint ChaCha20 counter space for random-access arena
constexpr size_t   kMaxLabels        = 2000000u;
constexpr size_t   kMaxSubs          = 2000000u;
constexpr size_t   kMaxArenaBytes    = 256u << 20;   // 256 MiB

constexpr size_t   kHotLabelSlots    = 1024u;        // 1,024 active slots + 64 quarantined buffers
constexpr size_t   kLabelQuarantine  = 64u;
constexpr size_t   kLabelBufPool     = kHotLabelSlots + kLabelQuarantine;  // 1,088 decoupled buffers
constexpr size_t   kHotLabelIdxSize  = 2048u;        // <= 50% load factor, Knuth backward-shift deletion
constexpr size_t   kHotLabelIdxMask  = kHotLabelIdxSize - 1u;
constexpr size_t   kHotSubSlots      = 64u;          // 64 active slots + 16 quarantined buffers
constexpr size_t   kSubQuarantine    = 16u;
constexpr size_t   kSubBufPool       = kHotSubSlots + kSubQuarantine;      // 80 decoupled buffers
constexpr size_t   kHotSubIdxSize    = 128u;
constexpr size_t   kHotSubIdxMask    = kHotSubIdxSize - 1u;
constexpr size_t   kHotSlotBufCap    = 1024u;

struct BinaryPackHeader {
    uint32_t magic;
    uint32_t version;
    uint32_t labelCount;
    uint32_t subCount;
    uint32_t arenaBytes;
    uint32_t reserved;
};
static_assert(sizeof(BinaryPackHeader) == 24);

#pragma pack(push, 1)
struct BinaryPackHeaderV2 {
    uint32_t magic;         // +0x00 "AVPK"
    uint32_t version;       // +0x04 2
    uint32_t flags;         // +0x08 bit 0 = kFlagEncrypted, bit 1 = kFlagHostBound
    uint32_t reserved;      // +0x0C bit 0 = ShapingMode::Logical
    uint32_t labelCount;    // +0x10
    uint32_t subCount;      // +0x14
    uint32_t arenaBytes;    // +0x18
    uint32_t payloadBytes;  // +0x1C exact byte length of encrypted payload (index + encArena)
    uint8_t  nonce[12];     // +0x20 96-bit ChaCha20 nonce
    uint32_t brandLen;      // +0x2C 14..31
    char     brand[32];     // +0x30 NUL-padded brand tag (e.g. "By LivingPrism")
    uint8_t  mac[32];       // +0x50 HMAC-SHA256(macKey, header[0..0x50) || ciphertext)
};
#pragma pack(pop)
static_assert(sizeof(BinaryPackHeaderV2) == 0x70);
static_assert(offsetof(BinaryPackHeaderV2, mac) == 0x50);

struct BinaryLabelRec {
    uint32_t hash;
    uint32_t offset;
};
static_assert(sizeof(BinaryLabelRec) == 8);

struct BinarySubRec {
    uint64_t hash;
    uint32_t offset;
    uint32_t reserved;
};
static_assert(sizeof(BinarySubRec) == 16);

struct BinaryLabelRecV2 {
    uint32_t hash;
    uint32_t offset;
    uint32_t len;
};
static_assert(sizeof(BinaryLabelRecV2) == 12);

struct BinarySubRecV2 {
    uint64_t hash;
    uint32_t offset;
    uint32_t len;
};
static_assert(sizeof(BinarySubRecV2) == 16);

size_t clampIncompleteUtf8Tail(const char* buf, size_t len) noexcept {
    if (!buf || len == 0u) return 0u;
    size_t cpy = len;
    while (cpy > 0u && (static_cast<uint8_t>(buf[cpy - 1u]) & 0xC0u) == 0x80u) {
        --cpy;
    }
    if (cpy == 0u) return 0u;
    const size_t leadIdx = cpy - 1u;
    const uint8_t lead = static_cast<uint8_t>(buf[leadIdx]);
    size_t expected = 1u;
    if ((lead & 0x80u) == 0x00u)      expected = 1u;
    else if ((lead & 0xE0u) == 0xC0u) expected = 2u;
    else if ((lead & 0xF0u) == 0xE0u) expected = 3u;
    else if ((lead & 0xF8u) == 0xF0u) expected = 4u;
    if (len - leadIdx < expected) return leadIdx;
    return len;
}

bool isValidBrandTag(std::string_view brand) noexcept {
    static constexpr std::string_view kReq = TextPack::kRequiredBrandPrefix;
    if (brand.size() < kReq.size() || brand.size() >= 32u) return false;
    if (brand.substr(0, kReq.size()) != kReq) return false;
    for (char c : brand) {
        if (c == '\0' || c == '\r' || c == '\n') return false;
    }
    return true;
}

struct ByteVecWiper {
    std::vector<uint8_t>& v;
    ~ByteVecWiper() noexcept {
        if (!v.empty()) crypto::secureZero(v.data(), v.size());
    }
};

// Sanitize a harvested string to single-line TSV-safe UTF-8 (replaces \t/\r/\n with spaces).
void appendSanitizedTsvField(std::string& dst, std::string_view src) {
    dst.reserve(dst.size() + src.size());
    for (char c : src) {
        if (c == '\t' || c == '\r' || c == '\n') dst.push_back(' ');
        else dst.push_back(c);
    }
}

// UTF-8 safe copy into dst[pos..dstCap-2]: never truncates in the middle of a multibyte codepoint.
void appendUtf8Safe(char* dst, size_t dstCap, size_t& pos, std::string_view sv) noexcept {
    if (dstCap <= 1 || pos >= dstCap - 1 || sv.empty()) return;
    const size_t avail = (dstCap - 1) - pos;
    size_t cpy = (std::min)(avail, sv.size());
    if (cpy < sv.size()) {
        while (cpy > 0 && (static_cast<uint8_t>(sv[cpy]) & 0xC0u) == 0x80u) {
            --cpy;
        }
        if (cpy > 0) {
            size_t back = cpy - 1;
            while (back > 0 && (static_cast<uint8_t>(sv[back]) & 0xC0u) == 0x80u) {
                --back;
            }
            const uint8_t lead = static_cast<uint8_t>(sv[back]);
            size_t expectedLen = 1;
            if ((lead & 0x80u) == 0x00u)      expectedLen = 1;
            else if ((lead & 0xE0u) == 0xC0u) expectedLen = 2;
            else if ((lead & 0xF0u) == 0xE0u) expectedLen = 3;
            else if ((lead & 0xF8u) == 0xF0u) expectedLen = 4;
            if (cpy - back < expectedLen) {
                cpy = back;
            }
        }
    }
    if (cpy > 0) {
        std::memcpy(dst + pos, sv.data(), cpy);
        pos += cpy;
    }
}

// Finds the byte offset of the first RAGE/HTML/newline line break in a shaped subtitle body.
size_t findFirstLineBreak(std::string_view s) noexcept {
    const size_t n = s.size();
    for (size_t i = 0; i < n; ++i) {
        const char c = s[i];
        if (c == '\n') return i;
        if (c == '\r' && i + 1 < n && s[i + 1] == '\n') return i;
        if (c == '~' && i + 2 < n && (s[i + 1] == 'n' || s[i + 1] == 'N') && s[i + 2] == '~') {
            return i;
        }
        if (c == '<' && i + 3 < n &&
            (s[i + 1] == 'b' || s[i + 1] == 'B') &&
            (s[i + 2] == 'r' || s[i + 2] == 'R')) {
            if (s[i + 3] == '>') return i;
            if (s[i + 3] == '/' && i + 4 < n && s[i + 4] == '>') return i;
            if (s[i + 3] == ' ' && i + 5 < n && s[i + 4] == '/' && s[i + 5] == '>') return i;
        }
    }
    return std::string_view::npos;
}

}  // namespace

// ---- Hashes -----------------------------------------------------------------------------------
uint32_t joaatLower(std::string_view s) noexcept {
    uint32_t h = 0u;
    for (char ch : s) {
        unsigned char c = static_cast<unsigned char>(ch);
        if (c >= 'A' && c <= 'Z') c = static_cast<unsigned char>(c - 'A' + 'a');
        h += c;
        h += (h << 10);
        h ^= (h >> 6);
    }
    h += (h << 3);
    h ^= (h >> 11);
    h += (h << 15);
    return h;
}

uint32_t joaatCaseSensitive(std::string_view s) noexcept {
    uint32_t h = 0u;
    for (char ch : s) {
        h += static_cast<unsigned char>(ch);
        h += (h << 10);
        h ^= (h >> 6);
    }
    h += (h << 3);
    h ^= (h >> 11);
    h += (h << 15);
    return h;
}

uint64_t fnv1a64(std::string_view s) noexcept {
    uint64_t h = 14695981039346656037ull;
    for (char ch : s) {
        h ^= static_cast<uint64_t>(static_cast<unsigned char>(ch));
        h *= 1099511628211ull;
    }
    return (h == 0u) ? 1u : h;  // Reserve 0 as empty table sentinel
}

uint32_t parseLabelKeyHash(std::string_view key) noexcept {
    const std::string_view k = trimView(key);
    if (k.empty()) return 0u;
    uint64_t hex = 0u;
    if (parseHex64Strict(k, hex)) {
        return (hex <= 0xFFFFFFFFull) ? static_cast<uint32_t>(hex) : 0u;
    }
    return joaatLower(k);
}

// ---- Decoupled Hot Buffer Pool (Inline <1KB + Lossless Overflow) + Clock + Quarantine ---------
struct HotBuf {
    char              inlineBuf[kHotSlotBufCap]{};
    std::vector<char> overflow;  // Used ONLY when rec.len >= kHotSlotBufCap (0 allocs on normal strings)

    void wipeAndClear() noexcept {
        crypto::secureZero(inlineBuf, sizeof(inlineBuf));
        if (!overflow.empty()) {
            crypto::secureZero(overflow.data(), overflow.size());
            overflow.clear();
            overflow.shrink_to_fit();
        }
    }
};

char* decryptIntoHotBuf(HotBuf& dstBuf, const uint8_t encKey[32], const uint8_t encNonce[12],
                        const uint8_t* encArena, uint32_t offset, uint32_t len) noexcept {
    dstBuf.wipeAndClear();
    if (len < kHotSlotBufCap) {
        crypto::chacha20XorAtOffset(encKey, kArenaBaseCounter, encNonce, offset,
                                    encArena + offset,
                                    reinterpret_cast<uint8_t*>(dstBuf.inlineBuf), len);
        dstBuf.inlineBuf[len] = '\0';
        return dstBuf.inlineBuf;
    }
    try {
        dstBuf.overflow.resize(static_cast<size_t>(len) + 1u);
        crypto::chacha20XorAtOffset(encKey, kArenaBaseCounter, encNonce, offset,
                                    encArena + offset,
                                    reinterpret_cast<uint8_t*>(dstBuf.overflow.data()), len);
        dstBuf.overflow[len] = '\0';
        return dstBuf.overflow.data();
    } catch (...) {
        // Extreme OOM fallback: stay noexcept and UTF-8 safe inside inlineBuf.
        dstBuf.overflow.clear();
        size_t cpyLen = kHotSlotBufCap - 1u;
        crypto::chacha20XorAtOffset(encKey, kArenaBaseCounter, encNonce, offset,
                                    encArena + offset,
                                    reinterpret_cast<uint8_t*>(dstBuf.inlineBuf), cpyLen);
        cpyLen = clampIncompleteUtf8Tail(dstBuf.inlineBuf, cpyLen);
        dstBuf.inlineBuf[cpyLen] = '\0';
        return dstBuf.inlineBuf;
    }
}

struct TextPack::HotLabelCache {
    struct Slot {
        SyntheticTextEntry   entry{};
        uint32_t             bufIdx = 0u;
        std::atomic<uint8_t> ref{0u};
    };
    struct IdxSlot {
        uint32_t hash    = 0u;  // 0 = empty
        uint32_t slotIdx = 0u;
    };

    SRWLOCK               lock      = SRWLOCK_INIT;
    uint32_t              clockHand = 0u;
    uint32_t              qHead     = 0u;
    std::atomic<uint64_t> decryptCount{0ull};
    IdxSlot               idxTable[kHotLabelIdxSize]{};
    Slot                  slots[kHotLabelSlots]{};
    HotBuf                bufPool[kLabelBufPool]{};
    uint32_t              quarantine[kLabelQuarantine]{};

    HotLabelCache() noexcept {
        InitializeSRWLock(&lock);
        for (uint32_t i = 0u; i < kHotLabelSlots; ++i) {
            slots[i].bufIdx         = i;
            slots[i].entry.vtable   = kSyntheticVtable;
            slots[i].entry.utf8Text = bufPool[i].inlineBuf;
            slots[i].entry.hash     = 0u;
            slots[i].entry.reserved = 0u;
            slots[i].ref.store(0u, std::memory_order_relaxed);
            bufPool[i].inlineBuf[0] = '\0';
        }
        for (uint32_t q = 0u; q < kLabelQuarantine; ++q) {
            quarantine[q] = static_cast<uint32_t>(kHotLabelSlots) + q;
        }
    }

    ~HotLabelCache() noexcept {
        for (Slot& s : slots) {
            s.entry.hash = 0u;
            std::atomic_ref<const char*>(s.entry.utf8Text).store(nullptr, std::memory_order_release);
        }
        for (HotBuf& b : bufPool) {
            b.wipeAndClear();
        }
        crypto::secureZero(idxTable, sizeof(idxTable));
    }

    static size_t bucketOf(uint32_t hash) noexcept {
        return (static_cast<size_t>(hash) * 2654435761u) & kHotLabelIdxMask;
    }

    int32_t findSlotUnlocked(uint32_t hash) const noexcept {
        size_t idx = bucketOf(hash);
        for (;;) {
            const IdxSlot cur = idxTable[idx];
            if (cur.hash == 0u) return -1;
            if (cur.hash == hash) return static_cast<int32_t>(cur.slotIdx);
            idx = (idx + 1u) & kHotLabelIdxMask;
        }
    }

    uint32_t selectClockVictimUnlocked() noexcept {
        for (;;) {
            const uint32_t cand = clockHand;
            clockHand = (clockHand + 1u) & static_cast<uint32_t>(kHotLabelSlots - 1u);
            if (slots[cand].entry.hash == 0u) return cand;
            if (slots[cand].ref.load(std::memory_order_relaxed) == 0u) return cand;
            slots[cand].ref.store(0u, std::memory_order_relaxed);
        }
    }

    void eraseHashUnlocked(uint32_t hash) noexcept {
        if (hash == 0u) return;
        size_t hole = bucketOf(hash);
        for (;;) {
            if (idxTable[hole].hash == 0u) return;
            if (idxTable[hole].hash == hash) break;
            hole = (hole + 1u) & kHotLabelIdxMask;
        }
        size_t cur = hole;
        for (;;) {
            cur = (cur + 1u) & kHotLabelIdxMask;
            const uint32_t k = idxTable[cur].hash;
            if (k == 0u) break;
            const size_t natural = bucketOf(k);
            if (((cur - natural) & kHotLabelIdxMask) >= ((cur - hole) & kHotLabelIdxMask)) {
                idxTable[hole] = idxTable[cur];
                hole = cur;
            }
        }
        idxTable[hole] = IdxSlot{};
    }

    void insertHashUnlocked(uint32_t hash, uint32_t slotIdx) noexcept {
        size_t idx = bucketOf(hash);
        while (idxTable[idx].hash != 0u) {
            if (idxTable[idx].hash == hash) {
                idxTable[idx].slotIdx = slotIdx;
                return;
            }
            idx = (idx + 1u) & kHotLabelIdxMask;
        }
        idxTable[idx] = IdxSlot{hash, slotIdx};
    }

    // Populates a victim slot using the oldest quarantined buffer (retired >= 64 evictions ago),
    // decrypts completely BEFORE atomic release publish, and retires oldBufIdx into quarantine.
    Slot& populateMissUnlocked(uint32_t hash, const uint8_t encKey[32], const uint8_t encNonce[12],
                               const uint8_t* encArena, uint32_t offset, uint32_t len) noexcept {
        const uint32_t victimIdx = selectClockVictimUnlocked();
        const uint32_t newBufIdx = quarantine[qHead];
        char* targetPtr = decryptIntoHotBuf(bufPool[newBufIdx], encKey, encNonce, encArena, offset, len);

        Slot& slot = slots[victimIdx];
        const uint32_t oldBufIdx = slot.bufIdx;
        if (slot.entry.hash != 0u) {
            eraseHashUnlocked(slot.entry.hash);
        }
        std::atomic_ref<const char*>(slot.entry.utf8Text).store(targetPtr, std::memory_order_release);
        slot.bufIdx     = newBufIdx;
        slot.entry.hash = hash;
        slot.ref.store(1u, std::memory_order_relaxed);

        // Old buffer stays intact & readable in quarantine for the next 64 evictions!
        quarantine[qHead] = oldBufIdx;
        qHead = (qHead + 1u) & static_cast<uint32_t>(kLabelQuarantine - 1u);

        insertHashUnlocked(hash, victimIdx);
        decryptCount.fetch_add(1ull, std::memory_order_relaxed);
        return slot;
    }
};

struct TextPack::HotSubCache {
    struct Slot {
        uint64_t             hash    = 0u;
        const char*          textPtr = nullptr;
        uint32_t             bufIdx  = 0u;
        std::atomic<uint8_t> ref{0u};
    };
    struct IdxSlot {
        uint64_t hash    = 0u;  // 0 = empty
        uint32_t slotIdx = 0u;
    };

    SRWLOCK               lock      = SRWLOCK_INIT;
    uint32_t              clockHand = 0u;
    uint32_t              qHead     = 0u;
    std::atomic<uint64_t> decryptCount{0ull};
    IdxSlot               idxTable[kHotSubIdxSize]{};
    Slot                  slots[kHotSubSlots]{};
    HotBuf                bufPool[kSubBufPool]{};
    uint32_t              quarantine[kSubQuarantine]{};

    HotSubCache() noexcept {
        InitializeSRWLock(&lock);
        for (uint32_t i = 0u; i < kHotSubSlots; ++i) {
            slots[i].hash    = 0u;
            slots[i].bufIdx  = i;
            slots[i].textPtr = bufPool[i].inlineBuf;
            slots[i].ref.store(0u, std::memory_order_relaxed);
            bufPool[i].inlineBuf[0] = '\0';
        }
        for (uint32_t q = 0u; q < kSubQuarantine; ++q) {
            quarantine[q] = static_cast<uint32_t>(kHotSubSlots) + q;
        }
    }

    ~HotSubCache() noexcept {
        for (Slot& s : slots) {
            s.hash = 0u;
            std::atomic_ref<const char*>(s.textPtr).store(nullptr, std::memory_order_release);
        }
        for (HotBuf& b : bufPool) {
            b.wipeAndClear();
        }
        crypto::secureZero(idxTable, sizeof(idxTable));
    }

    static size_t bucketOf(uint64_t hash) noexcept {
        return static_cast<size_t>(hash ^ (hash >> 32)) & kHotSubIdxMask;
    }

    int32_t findSlotUnlocked(uint64_t hash) const noexcept {
        size_t idx = bucketOf(hash);
        for (;;) {
            const IdxSlot cur = idxTable[idx];
            if (cur.hash == 0u) return -1;
            if (cur.hash == hash) return static_cast<int32_t>(cur.slotIdx);
            idx = (idx + 1u) & kHotSubIdxMask;
        }
    }

    uint32_t selectClockVictimUnlocked() noexcept {
        for (;;) {
            const uint32_t cand = clockHand;
            clockHand = (clockHand + 1u) & static_cast<uint32_t>(kHotSubSlots - 1u);
            if (slots[cand].hash == 0u) return cand;
            if (slots[cand].ref.load(std::memory_order_relaxed) == 0u) return cand;
            slots[cand].ref.store(0u, std::memory_order_relaxed);
        }
    }

    void eraseHashUnlocked(uint64_t hash) noexcept {
        if (hash == 0u) return;
        size_t hole = bucketOf(hash);
        for (;;) {
            if (idxTable[hole].hash == 0u) return;
            if (idxTable[hole].hash == hash) break;
            hole = (hole + 1u) & kHotSubIdxMask;
        }
        size_t cur = hole;
        for (;;) {
            cur = (cur + 1u) & kHotSubIdxMask;
            const uint64_t k = idxTable[cur].hash;
            if (k == 0u) break;
            const size_t natural = bucketOf(k);
            if (((cur - natural) & kHotSubIdxMask) >= ((cur - hole) & kHotSubIdxMask)) {
                idxTable[hole] = idxTable[cur];
                hole = cur;
            }
        }
        idxTable[hole] = IdxSlot{};
    }

    void insertHashUnlocked(uint64_t hash, uint32_t slotIdx) noexcept {
        size_t idx = bucketOf(hash);
        while (idxTable[idx].hash != 0u) {
            if (idxTable[idx].hash == hash) {
                idxTable[idx].slotIdx = slotIdx;
                return;
            }
            idx = (idx + 1u) & kHotSubIdxMask;
        }
        idxTable[idx] = IdxSlot{hash, slotIdx};
    }

    const char* populateMissUnlocked(uint64_t hash, const uint8_t encKey[32], const uint8_t encNonce[12],
                                     const uint8_t* encArena, uint32_t offset, uint32_t len) noexcept {
        const uint32_t victimIdx = selectClockVictimUnlocked();
        const uint32_t newBufIdx = quarantine[qHead];
        char* targetPtr = decryptIntoHotBuf(bufPool[newBufIdx], encKey, encNonce, encArena, offset, len);

        Slot& slot = slots[victimIdx];
        const uint32_t oldBufIdx = slot.bufIdx;
        if (slot.hash != 0u) {
            eraseHashUnlocked(slot.hash);
        }
        std::atomic_ref<const char*>(slot.textPtr).store(targetPtr, std::memory_order_release);
        slot.bufIdx = newBufIdx;
        slot.hash   = hash;
        slot.ref.store(1u, std::memory_order_relaxed);

        quarantine[qHead] = oldBufIdx;
        qHead = (qHead + 1u) & static_cast<uint32_t>(kSubQuarantine - 1u);

        insertHashUnlocked(hash, victimIdx);
        decryptCount.fetch_add(1ull, std::memory_order_relaxed);
        return targetPtr;
    }
};

const void* const* syntheticTextEntryVtable() noexcept {
    return kSyntheticVtable;
}

void TextPack::clearEncryptedRuntimeState() noexcept {
    hotLabels_.reset();
    hotSubs_.reset();
    crypto::secureZero(encKey_, sizeof(encKey_));
    crypto::secureZero(encNonce_, sizeof(encNonce_));
    if (!encArena_.empty()) {
        crypto::secureZero(encArena_.data(), encArena_.size());
    }
    encArena_.clear();
    encLabelTable_.clear();
    encSubTable_.clear();
    encLabelMask_     = 0u;
    encSubMask_       = 0u;
    encLabelCount_    = 0u;
    encSubCount_      = 0u;
    totalLabelCount_  = 0u;
    totalSubCount_    = 0u;
    encryptedRuntime_ = false;
    loadedHostBound_  = false;
}

bool TextPack::hasEncryptedLabelHash(uint32_t hash) const noexcept {
    if (!encryptedRuntime_ || hash == 0u || encLabelTable_.empty()) return false;
    size_t idx = (static_cast<size_t>(hash) * 2654435761u) & encLabelMask_;
    for (;;) {
        const EncLabelSlot s = encLabelTable_[idx];
        if (s.hash == 0u) return false;
        if (s.hash == hash) return true;
        idx = (idx + 1u) & encLabelMask_;
    }
}

bool TextPack::hasEncryptedSubHash(uint64_t hash) const noexcept {
    if (!encryptedRuntime_ || hash == 0u || encSubTable_.empty()) return false;
    size_t idx = static_cast<size_t>(hash ^ (hash >> 32)) & encSubMask_;
    for (;;) {
        const EncSubSlot s = encSubTable_[idx];
        if (s.hash == 0u) return false;
        if (s.hash == hash) return true;
        idx = (idx + 1u) & encSubMask_;
    }
}

uint64_t TextPack::onDemandDecryptCount() const noexcept {
    uint64_t n = 0ull;
    if (hotLabels_) n += hotLabels_->decryptCount.load(std::memory_order_relaxed);
    if (hotSubs_)   n += hotSubs_->decryptCount.load(std::memory_order_relaxed);
    return n;
}

TextPack::TextPack() = default;

TextPack::~TextPack() noexcept {
    clearEncryptedRuntimeState();
    if (!arena_.empty()) {
        crypto::secureZero(arena_.data(), arena_.size());
    }
    for (PendingLabel& pl : pendingLabels_) {
        if (!pl.shaped.empty()) crypto::secureZero(pl.shaped.data(), pl.shaped.size());
    }
    for (PendingSub& ps : pendingSubs_) {
        if (!ps.shaped.empty()) crypto::secureZero(ps.shaped.data(), ps.shaped.size());
    }
}

// ---- TextPack Staging & Finalization ----------------------------------------------------------
void TextPack::addLabel(uint32_t hash, std::string_view arabicUtf8,
                        shaper::ShapingMode mode, bool stripDiacritics, size_t wrapVisualCols) {
    if (hash == 0u || arabicUtf8.empty()) return;
    mode_ = mode;
    finalized_ = false;
    std::string shaped;
    if (mode == shaper::ShapingMode::VisualRtl && wrapVisualCols > 0) {
        const std::string wrapped = shaper::wrapRtlLogical(arabicUtf8, wrapVisualCols);
        shaped = shaper::shapeVisualRtlUtf8(wrapped, stripDiacritics);
    } else {
        shaped = shaper::shapeUtf8(arabicUtf8, mode, stripDiacritics);
    }
    pendingLabels_.push_back(PendingLabel{hash, std::move(shaped)});
}

void TextPack::addLabelByName(std::string_view labelOrHex, std::string_view arabicUtf8,
                              shaper::ShapingMode mode, bool stripDiacritics, size_t wrapVisualCols) {
    const uint32_t h = parseLabelKeyHash(labelOrHex);
    if (h != 0u) addLabel(h, arabicUtf8, mode, stripDiacritics, wrapVisualCols);
}

void TextPack::addSubtitle(std::string_view englishOrHex64, std::string_view arabicUtf8,
                           shaper::ShapingMode mode, bool stripDiacritics, size_t wrapVisualCols) {
    const std::string_view k = trimView(englishOrHex64);
    if (k.empty() || arabicUtf8.empty()) return;
    uint64_t h = 0u;
    if (!parseHex64Strict(k, h) || h == 0u) {
        h = fnv1a64(k);
    }
    mode_ = mode;
    finalized_ = false;
    std::string shaped;
    if (mode == shaper::ShapingMode::VisualRtl && wrapVisualCols > 0) {
        const std::string wrapped = shaper::wrapRtlLogical(arabicUtf8, wrapVisualCols);
        shaped = shaper::shapeVisualRtlUtf8(wrapped, stripDiacritics);
    } else {
        shaped = shaper::shapeUtf8(arabicUtf8, mode, stripDiacritics);
    }
    pendingSubs_.push_back(PendingSub{h, std::move(shaped)});
}

void TextPack::addSpeakerName(std::string_view englishSpeaker, std::string_view arabicSpeaker) {
    addSpeakerName(englishSpeaker, arabicSpeaker, mode_);
}

void TextPack::addSpeakerName(std::string_view englishSpeaker, std::string_view arabicSpeaker,
                              shaper::ShapingMode mode) {
    const std::string_view eng = trimView(englishSpeaker);
    if (eng.empty() || arabicSpeaker.empty()) return;
    // Also index as lowercase label hash in case a UI label queries the character name directly.
    addLabel(joaatLower(eng), arabicSpeaker, mode, false, 0);
}

size_t TextPack::loadLabelsTsvText(std::string_view tsvContent, shaper::ShapingMode mode,
                                   bool stripDiacritics, size_t wrapVisualCols) {
    mode_ = mode;
    size_t loaded = 0;
    std::istringstream in{std::string(tsvContent)};
    std::string line;
    bool first = true;
    while (std::getline(in, line)) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (first) {
            first = false;
            if (line.size() >= 3 && static_cast<unsigned char>(line[0]) == 0xEF &&
                static_cast<unsigned char>(line[1]) == 0xBB &&
                static_cast<unsigned char>(line[2]) == 0xBF) {
                line.erase(0, 3);
            }
        }
        const std::string_view sv = trimView(line);
        if (sv.empty() || sv.front() == '#' || sv.front() == ';') continue;
        const size_t tab1 = line.find('\t');
        if (tab1 == std::string::npos) continue;
        const std::string_view key = trimView(std::string_view(line).substr(0, tab1));
        if (key == "hash" || key == "label" || key == "key" || key == "english_label") continue;

        const size_t tab2 = line.find('\t', tab1 + 1);
        const std::string_view val = trimView(
            (tab2 == std::string::npos)
                ? std::string_view(line).substr(tab1 + 1)
                : std::string_view(line).substr(tab1 + 1, tab2 - tab1 - 1));
        const uint32_t h = parseLabelKeyHash(key);
        if (h == 0u || val.empty()) continue;
        addLabel(h, val, mode, stripDiacritics, wrapVisualCols);
        ++loaded;
    }
    return loaded;
}

size_t TextPack::loadSubtitlesTsvText(std::string_view tsvContent, shaper::ShapingMode mode,
                                      bool stripDiacritics, size_t wrapVisualCols) {
    mode_ = mode;
    size_t loaded = 0;
    std::istringstream in{std::string(tsvContent)};
    std::string line;
    bool first = true;
    while (std::getline(in, line)) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (first) {
            first = false;
            if (line.size() >= 3 && static_cast<unsigned char>(line[0]) == 0xEF &&
                static_cast<unsigned char>(line[1]) == 0xBB &&
                static_cast<unsigned char>(line[2]) == 0xBF) {
                line.erase(0, 3);
            }
        }
        const std::string_view sv = trimView(line);
        if (sv.empty() || sv.front() == '#' || sv.front() == ';') continue;
        const size_t tab1 = line.find('\t');
        if (tab1 == std::string::npos) continue;
        const std::string_view key = trimView(std::string_view(line).substr(0, tab1));
        if (key == "hash" || key == "english" || key == "key" || key == "english_label") continue;

        const size_t tab2 = line.find('\t', tab1 + 1);
        const std::string_view val = trimView(
            (tab2 == std::string::npos)
                ? std::string_view(line).substr(tab1 + 1)
                : std::string_view(line).substr(tab1 + 1, tab2 - tab1 - 1));
        if (key.empty() || val.empty()) continue;
        addSubtitle(key, val, mode, stripDiacritics, wrapVisualCols);
        ++loaded;
    }
    return loaded;
}

size_t TextPack::loadLabelsTsvFile(const std::wstring& path, shaper::ShapingMode mode,
                                   bool stripDiacritics, size_t wrapVisualCols) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return 0;
    std::ostringstream ss;
    ss << in.rdbuf();
    return loadLabelsTsvText(ss.str(), mode, stripDiacritics, wrapVisualCols);
}

size_t TextPack::loadSubtitlesTsvFile(const std::wstring& path, shaper::ShapingMode mode,
                                      bool stripDiacritics, size_t wrapVisualCols) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return 0;
    std::ostringstream ss;
    ss << in.rdbuf();
    return loadSubtitlesTsvText(ss.str(), mode, stripDiacritics, wrapVisualCols);
}

void TextPack::unfinalizeForOverride() {
    if (!finalized_) return;
    pendingLabels_.reserve(pendingLabels_.size() + entries_.size());
    for (const SyntheticTextEntry& e : entries_) {
        if (e.hash != 0u && e.utf8Text && e.utf8Text[0] != '\0') {
            pendingLabels_.push_back(PendingLabel{e.hash, std::string(e.utf8Text)});
        }
    }
    pendingSubs_.reserve(pendingSubs_.size() + subCount_);
    for (const SubSlot& s : subTable_) {
        if (s.hash != 0u && s.textOffset < arena_.size()) {
            const char* txt = arena_.data() + s.textOffset;
            if (txt[0] != '\0') {
                pendingSubs_.push_back(PendingSub{s.hash, std::string(txt)});
            }
        }
    }
    arena_.clear();
    entries_.clear();
    labelTable_.clear();
    subTable_.clear();
    labelMask_  = 0;
    subMask_    = 0;
    labelCount_ = 0;
    subCount_   = 0;
    finalized_  = false;
}

void TextPack::finalize() {
    // Deduplicate (last-write-wins so user overrides take precedence over starter pack).
    std::unordered_map<uint32_t, std::string> uniqLabels;
    uniqLabels.reserve(pendingLabels_.size());
    for (auto& pl : pendingLabels_) {
        if (pl.hash != 0u && !pl.shaped.empty()) {
            uniqLabels[pl.hash] = std::move(pl.shaped);
        }
    }
    pendingLabels_.clear();
    pendingLabels_.shrink_to_fit();

    std::unordered_map<uint64_t, std::string> uniqSubs;
    uniqSubs.reserve(pendingSubs_.size());
    for (auto& ps : pendingSubs_) {
        if (ps.hash != 0u && !ps.shaped.empty()) {
            uniqSubs[ps.hash] = std::move(ps.shaped);
        }
    }
    pendingSubs_.clear();
    pendingSubs_.shrink_to_fit();

    arena_.clear();
    entries_.clear();
    labelTable_.clear();
    subTable_.clear();

    // Intern identical shaped strings across labels & subtitles into immutable arena_
    // (100% AVPK v1 & v2 wire-compatible; eliminates duplicate label/subtitle string storage!).
    std::unordered_map<std::string_view, uint32_t> intern;
    intern.reserve(uniqLabels.size() + uniqSubs.size());

    size_t maxTotalBytes = 1;  // offset 0 reserved as empty NUL
    for (const auto& kv : uniqLabels) maxTotalBytes += kv.second.size() + 1;
    for (const auto& kv : uniqSubs)   maxTotalBytes += kv.second.size() + 1;
    arena_.reserve(maxTotalBytes);
    arena_.push_back('\0');

    auto internToArena = [&](const std::string& s) -> uint32_t {
        const std::string_view sv(s);
        const auto it = intern.find(sv);
        if (it != intern.end()) return it->second;
        const uint32_t off = static_cast<uint32_t>(arena_.size());
        arena_.insert(arena_.end(), s.begin(), s.end());
        arena_.push_back('\0');
        intern.emplace(sv, off);
        return off;
    };

    // Build label & subtitle offsets first, shrink arena_ cleanly, then fix up const char* pointers.
    std::vector<std::pair<uint32_t, uint32_t>> labelOffsets;
    labelOffsets.reserve(uniqLabels.size());
    for (const auto& kv : uniqLabels) {
        labelOffsets.emplace_back(kv.first, internToArena(kv.second));
    }

    std::vector<std::pair<uint64_t, uint32_t>> subOffsets;
    subOffsets.reserve(uniqSubs.size());
    for (const auto& kv : uniqSubs) {
        subOffsets.emplace_back(kv.first, internToArena(kv.second));
    }
    intern.clear();
    arena_.shrink_to_fit();

    // Populate SyntheticTextEntry table with permanent pointers into frozen arena_.
    entries_.resize(labelOffsets.size());
    for (size_t i = 0; i < labelOffsets.size(); ++i) {
        entries_[i].vtable   = kSyntheticVtable;
        entries_[i].utf8Text = arena_.data() + labelOffsets[i].second;
        entries_[i].hash     = labelOffsets[i].first;
        entries_[i].reserved = 0u;
    }

    // Build open-addressed power-of-two hash table for labels (<= 50% load factor).
    labelCount_ = labelOffsets.size();
    if (labelCount_ > 0) {
        const size_t cap = nextPow2(labelCount_ * 2u + 1u);
        labelTable_.assign(cap, LabelSlot{});
        labelMask_ = cap - 1u;
        for (size_t i = 0; i < labelOffsets.size(); ++i) {
            const uint32_t h = labelOffsets[i].first;
            size_t idx = (static_cast<size_t>(h) * 2654435761u) & labelMask_;
            while (labelTable_[idx].hash != 0u) idx = (idx + 1u) & labelMask_;
            labelTable_[idx] = LabelSlot{h, static_cast<uint32_t>(i)};
        }
    } else {
        labelMask_ = 0;
    }

    // Build open-addressed power-of-two hash table for subtitles (<= 50% load factor).
    subCount_ = subOffsets.size();
    if (subCount_ > 0) {
        const size_t cap = nextPow2(subCount_ * 2u + 1u);
        subTable_.assign(cap, SubSlot{});
        subMask_ = cap - 1u;
        for (const auto& kv : subOffsets) {
            size_t idx = static_cast<size_t>(kv.first ^ (kv.first >> 32)) & subMask_;
            while (subTable_[idx].hash != 0u) idx = (idx + 1u) & subMask_;
            subTable_[idx] = SubSlot{kv.first, kv.second};
        }
    } else {
        subMask_ = 0;
    }

    if (encryptedRuntime_) {
        // Recompute deduplicated totals across encrypted base + plaintext user TSV overrides
        // without EVER bulk-decrypting encArena_ into RAM!
        size_t extraL = 0u;
        for (const SyntheticTextEntry& e : entries_) {
            if (!hasEncryptedLabelHash(e.hash)) ++extraL;
        }
        size_t extraS = 0u;
        for (const SubSlot& s : subTable_) {
            if (s.hash != 0u && !hasEncryptedSubHash(s.hash)) ++extraS;
        }
        totalLabelCount_ = encLabelCount_ + extraL;
        totalSubCount_   = encSubCount_ + extraS;
    } else {
        totalLabelCount_ = labelCount_;
        totalSubCount_   = subCount_;
    }

    finalized_ = true;
}

bool TextPack::saveBinary(const std::wstring& path) const {
    if (!finalized_ || encryptedRuntime_) return false;
    if (entries_.size() > kMaxLabels || subCount_ > kMaxSubs ||
        arena_.empty() || arena_.size() > kMaxArenaBytes) {
        return false;
    }
    const std::wstring tmpPath = path + L".tmp";
    {
        std::ofstream out(tmpPath, std::ios::binary | std::ios::trunc);
        if (!out) return false;

        BinaryPackHeader hdr{};
        hdr.magic      = kPackMagic;
        hdr.version    = kPackVersionV1;
        hdr.labelCount = static_cast<uint32_t>(entries_.size());
        hdr.subCount   = static_cast<uint32_t>(subCount_);
        hdr.arenaBytes = static_cast<uint32_t>(arena_.size());
        hdr.reserved   = (mode_ == shaper::ShapingMode::Logical) ? 1u : 0u;
        out.write(reinterpret_cast<const char*>(&hdr), sizeof(hdr));

        for (const SyntheticTextEntry& e : entries_) {
            const uint32_t off = static_cast<uint32_t>(e.utf8Text - arena_.data());
            BinaryLabelRec rec{e.hash, off};
            out.write(reinterpret_cast<const char*>(&rec), sizeof(rec));
        }
        for (const SubSlot& s : subTable_) {
            if (s.hash == 0u) continue;
            BinarySubRec rec{s.hash, s.textOffset, 0u};
            out.write(reinterpret_cast<const char*>(&rec), sizeof(rec));
        }
        if (!arena_.empty()) {
            out.write(arena_.data(), static_cast<std::streamsize>(arena_.size()));
        }
        out.flush();
        const bool ok = out.good();
        out.close();
        if (!ok || out.fail()) {
            DeleteFileW(tmpPath.c_str());
            return false;
        }
    }
    if (!MoveFileExW(tmpPath.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        DeleteFileW(tmpPath.c_str());
        return false;
    }
    return true;
}

bool TextPack::saveBinaryEncrypted(const std::wstring& path, std::string_view brand, bool bindHost) const {
    if (!finalized_ || encryptedRuntime_ || path.empty()) return false;
    if (!isValidBrandTag(brand)) return false;
    if (entries_.size() > kMaxLabels || subCount_ > kMaxSubs ||
        arena_.empty() || arena_.size() > kMaxArenaBytes) {
        return false;
    }

    const uint64_t lBytes = static_cast<uint64_t>(entries_.size()) * sizeof(BinaryLabelRecV2);
    const uint64_t sBytes = static_cast<uint64_t>(subCount_) * sizeof(BinarySubRecV2);
    const uint64_t indexBytes64   = lBytes + sBytes;
    const uint64_t aBytes         = static_cast<uint64_t>(arena_.size());
    const uint64_t payloadBytes64 = indexBytes64 + aBytes;
    if (payloadBytes64 == 0ull || payloadBytes64 > UINT32_MAX) return false;

    std::vector<uint8_t> payload(static_cast<size_t>(payloadBytes64));
    ByteVecWiper payloadWiper{payload};

    size_t cur = 0u;
    for (const SyntheticTextEntry& e : entries_) {
        const size_t off = static_cast<size_t>(e.utf8Text - arena_.data());
        const size_t len = std::strlen(e.utf8Text);
        if (len == 0u || off + len >= arena_.size() || len > UINT32_MAX) return false;
        const BinaryLabelRecV2 rec{e.hash, static_cast<uint32_t>(off), static_cast<uint32_t>(len)};
        std::memcpy(payload.data() + cur, &rec, sizeof(rec));
        cur += sizeof(rec);
    }
    size_t writtenSubs = 0u;
    for (const SubSlot& s : subTable_) {
        if (s.hash == 0u) continue;
        if (writtenSubs >= subCount_) return false;
        if (s.textOffset >= arena_.size()) return false;
        const size_t len = std::strlen(arena_.data() + s.textOffset);
        if (len == 0u || static_cast<size_t>(s.textOffset) + len >= arena_.size() || len > UINT32_MAX) return false;
        const BinarySubRecV2 rec{s.hash, s.textOffset, static_cast<uint32_t>(len)};
        std::memcpy(payload.data() + cur, &rec, sizeof(rec));
        cur += sizeof(rec);
        ++writtenSubs;
    }
    if (writtenSubs != subCount_ || cur != static_cast<size_t>(indexBytes64)) return false;
    std::memcpy(payload.data() + cur, arena_.data(), arena_.size());
    cur += arena_.size();
    if (cur != payload.size()) return false;

    BinaryPackHeaderV2 hdr{};
    hdr.magic        = kPackMagic;
    hdr.version      = kPackVersionV2;
    hdr.flags        = kFlagEncrypted | (bindHost ? kFlagHostBound : 0u);
    hdr.reserved     = (mode_ == shaper::ShapingMode::Logical) ? 1u : 0u;
    hdr.labelCount   = static_cast<uint32_t>(entries_.size());
    hdr.subCount     = static_cast<uint32_t>(subCount_);
    hdr.arenaBytes   = static_cast<uint32_t>(arena_.size());
    hdr.payloadBytes = static_cast<uint32_t>(payload.size());
    crypto::generateFreshNonce12(payload.data(), payload.size(), hdr.nonce);
    hdr.brandLen     = static_cast<uint32_t>(brand.size());
    std::memcpy(hdr.brand, brand.data(), brand.size());

    // Encrypt-then-MAC with disjoint ChaCha20 counters:
    //   - Region 1 (index records): counter = 1.. (max ~875k blocks)
    //   - Region 2 (random-access arena): counter = kArenaBaseCounter (0x10000000..) -> ZERO counter overlap!
    crypto::Avpk2Keys keys;
    crypto::deriveAvpk2Keys(brand, keys);
    if (indexBytes64 > 0ull) {
        crypto::chacha20Xor(keys.encKey, 1u, hdr.nonce, payload.data(), static_cast<size_t>(indexBytes64));
    }
    crypto::chacha20Xor(keys.encKey, kArenaBaseCounter, hdr.nonce,
                        payload.data() + static_cast<size_t>(indexBytes64), arena_.size());

    {
        crypto::HmacSha256 hmac;
        hmac.init(keys.macKey, sizeof(keys.macKey));
        hmac.update(&hdr, offsetof(BinaryPackHeaderV2, mac));
        hmac.update(payload.data(), payload.size());
        hmac.final(hdr.mac);
    }

    const std::wstring tmpPath = path + L".tmp";
    {
        std::ofstream out(tmpPath, std::ios::binary | std::ios::trunc);
        if (!out) return false;
        out.write(reinterpret_cast<const char*>(&hdr), sizeof(hdr));
        out.write(reinterpret_cast<const char*>(payload.data()), static_cast<std::streamsize>(payload.size()));
        out.flush();
        const bool ok = out.good();
        out.close();
        if (!ok || out.fail()) {
            DeleteFileW(tmpPath.c_str());
            return false;
        }
    }
    if (!MoveFileExW(tmpPath.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        DeleteFileW(tmpPath.c_str());
        return false;
    }
    return true;
}

bool TextPack::loadBinary(const std::wstring& path, crypto::HostHandshakeFn hostHandshakeOverride) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return false;

    in.seekg(0, std::ios::end);
    const std::streamoff fileLenOff = in.tellg();
    if (fileLenOff < static_cast<std::streamoff>(sizeof(BinaryPackHeader))) return false;
    const uint64_t fileLen = static_cast<uint64_t>(fileLenOff);
    in.seekg(0, std::ios::beg);

    uint32_t prefix[2]{};
    if (!in.read(reinterpret_cast<char*>(prefix), sizeof(prefix))) return false;
    if (prefix[0] != kPackMagic) return false;
    in.seekg(0, std::ios::beg);

    if (prefix[1] == kPackVersionV1) {
        BinaryPackHeader hdr{};
        if (!in.read(reinterpret_cast<char*>(&hdr), sizeof(hdr))) return false;
        if (hdr.labelCount > kMaxLabels || hdr.subCount > kMaxSubs ||
            hdr.arenaBytes == 0u || hdr.arenaBytes > kMaxArenaBytes) {
            return false;
        }
        const uint64_t expectedLen =
            sizeof(BinaryPackHeader) +
            static_cast<uint64_t>(hdr.labelCount) * sizeof(BinaryLabelRec) +
            static_cast<uint64_t>(hdr.subCount) * sizeof(BinarySubRec) +
            static_cast<uint64_t>(hdr.arenaBytes);
        if (fileLen != expectedLen) return false;

        std::vector<BinaryLabelRec> lrecs(hdr.labelCount);
        if (hdr.labelCount > 0u && !in.read(reinterpret_cast<char*>(lrecs.data()),
                                            static_cast<std::streamsize>(lrecs.size() * sizeof(BinaryLabelRec)))) {
            return false;
        }
        std::vector<BinarySubRec> srecs(hdr.subCount);
        if (hdr.subCount > 0u && !in.read(reinterpret_cast<char*>(srecs.data()),
                                          static_cast<std::streamsize>(srecs.size() * sizeof(BinarySubRec)))) {
            return false;
        }
        std::vector<char> rawArena(hdr.arenaBytes);
        if (!in.read(rawArena.data(), static_cast<std::streamsize>(rawArena.size()))) return false;

        if (rawArena.empty() || rawArena.back() != '\0') return false;
        for (const BinaryLabelRec& r : lrecs) {
            if (r.hash == 0u || r.offset >= rawArena.size()) return false;
        }
        for (const BinarySubRec& r : srecs) {
            if (r.hash == 0u || r.offset >= rawArena.size()) return false;
        }

        std::vector<LabelSlot> newLabelTable;
        size_t newLabelMask = 0u;
        if (!lrecs.empty()) {
            const size_t cap = nextPow2(lrecs.size() * 2u + 1u);
            newLabelTable.assign(cap, LabelSlot{});
            newLabelMask = cap - 1u;
            for (size_t i = 0u; i < lrecs.size(); ++i) {
                size_t idx = (static_cast<size_t>(lrecs[i].hash) * 2654435761u) & newLabelMask;
                while (newLabelTable[idx].hash != 0u) {
                    if (newLabelTable[idx].hash == lrecs[i].hash) return false;
                    idx = (idx + 1u) & newLabelMask;
                }
                newLabelTable[idx] = LabelSlot{lrecs[i].hash, static_cast<uint32_t>(i)};
            }
        }

        std::vector<SubSlot> newSubTable;
        size_t newSubMask = 0u;
        if (!srecs.empty()) {
            const size_t cap = nextPow2(srecs.size() * 2u + 1u);
            newSubTable.assign(cap, SubSlot{});
            newSubMask = cap - 1u;
            for (const BinarySubRec& r : srecs) {
                size_t idx = static_cast<size_t>(r.hash ^ (r.hash >> 32)) & newSubMask;
                while (newSubTable[idx].hash != 0u) {
                    if (newSubTable[idx].hash == r.hash) return false;
                    idx = (idx + 1u) & newSubMask;
                }
                newSubTable[idx] = SubSlot{r.hash, r.offset};
            }
        }

        clearEncryptedRuntimeState();
        pendingLabels_.clear();
        pendingSubs_.clear();
        arena_ = std::move(rawArena);

        entries_.resize(lrecs.size());
        for (size_t i = 0u; i < lrecs.size(); ++i) {
            entries_[i].vtable   = kSyntheticVtable;
            entries_[i].utf8Text = arena_.data() + lrecs[i].offset;
            entries_[i].hash     = lrecs[i].hash;
            entries_[i].reserved = 0u;
        }

        labelCount_      = lrecs.size();
        labelTable_      = std::move(newLabelTable);
        labelMask_       = newLabelMask;
        subCount_        = srecs.size();
        subTable_        = std::move(newSubTable);
        subMask_         = newSubMask;
        totalLabelCount_ = labelCount_;
        totalSubCount_   = subCount_;
        mode_            = ((hdr.reserved & 1u) != 0u) ? shaper::ShapingMode::Logical : shaper::ShapingMode::VisualRtl;
        loadedVersion_   = kPackVersionV1;
        loadedBrand_.clear();
        finalized_       = true;
        return true;
    }

    if (prefix[1] == kPackVersionV2) {
        if (fileLen < sizeof(BinaryPackHeaderV2)) return false;
        BinaryPackHeaderV2 hdr{};
        if (!in.read(reinterpret_cast<char*>(&hdr), sizeof(hdr))) return false;

        constexpr uint32_t kAllowedFlags = kFlagEncrypted | kFlagHostBound;
        if ((hdr.flags & kFlagEncrypted) == 0u || (hdr.flags & ~kAllowedFlags) != 0u) return false;
        if ((hdr.reserved & ~1u) != 0u) return false;
        if (hdr.labelCount > kMaxLabels || hdr.subCount > kMaxSubs ||
            hdr.arenaBytes == 0u || hdr.arenaBytes > kMaxArenaBytes) {
            return false;
        }

        const uint64_t lBytes          = static_cast<uint64_t>(hdr.labelCount) * sizeof(BinaryLabelRecV2);
        const uint64_t sBytes          = static_cast<uint64_t>(hdr.subCount) * sizeof(BinarySubRecV2);
        const uint64_t indexBytes64    = lBytes + sBytes;
        const uint64_t expectedPayload = indexBytes64 + static_cast<uint64_t>(hdr.arenaBytes);
        if (expectedPayload > UINT32_MAX || hdr.payloadBytes != static_cast<uint32_t>(expectedPayload)) return false;
        if (fileLen != sizeof(BinaryPackHeaderV2) + expectedPayload) return false;

        if (hdr.brandLen >= sizeof(hdr.brand)) return false;
        for (size_t i = hdr.brandLen; i < sizeof(hdr.brand); ++i) {
            if (hdr.brand[i] != '\0') return false;
        }
        const std::string_view brandSv(hdr.brand, hdr.brandLen);
        if (!isValidBrandTag(brandSv)) return false;

        std::vector<uint8_t> ciphertext(hdr.payloadBytes);
        if (!in.read(reinterpret_cast<char*>(ciphertext.data()), static_cast<std::streamsize>(ciphertext.size()))) {
            return false;
        }

        // Fail-closed Encrypt-then-MAC verification BEFORE invoking any host callback or decrypting!
        crypto::Avpk2Keys keys;
        crypto::deriveAvpk2Keys(brandSv, keys);

        uint8_t calcMac[32]{};
        {
            crypto::HmacSha256 hmac;
            hmac.init(keys.macKey, sizeof(keys.macKey));
            hmac.update(&hdr, offsetof(BinaryPackHeaderV2, mac));
            hmac.update(ciphertext.data(), ciphertext.size());
            hmac.final(calcMac);
        }
        const bool macOk = crypto::constantTimeEqual(calcMac, hdr.mac, sizeof(calcMac));
        crypto::secureZero(calcMac, sizeof(calcMac));
        if (!macOk) return false;

        // Fail-closed Host Challenge-Response check strictly AFTER MAC verification & BEFORE decrypting Region 1!
        const bool hostBound = (hdr.flags & kFlagHostBound) != 0u;
        if (hostBound) {
            const bool hostOk = hostHandshakeOverride
                                    ? crypto::verifyHostHandshakeFn(hostHandshakeOverride)
                                    : crypto::verifyHostBinding(nullptr, true);
            if (!hostOk) return false;
        }

        // Decrypt ONLY Region 1 (tiny index tables); KEEP Region 2 (encArena) 100% ENCRYPTED IN RAM!
        std::vector<uint8_t> indexBuf(static_cast<size_t>(indexBytes64));
        ByteVecWiper indexWiper{indexBuf};
        if (indexBytes64 > 0ull) {
            std::memcpy(indexBuf.data(), ciphertext.data(), static_cast<size_t>(indexBytes64));
            crypto::chacha20Xor(keys.encKey, 1u, hdr.nonce, indexBuf.data(), indexBuf.size());
        }

        std::vector<BinaryLabelRecV2> lrecs(hdr.labelCount);
        std::vector<BinarySubRecV2>   srecs(hdr.subCount);
        if (lBytes > 0ull) {
            std::memcpy(lrecs.data(), indexBuf.data(), static_cast<size_t>(lBytes));
        }
        if (sBytes > 0ull) {
            std::memcpy(srecs.data(), indexBuf.data() + static_cast<size_t>(lBytes), static_cast<size_t>(sBytes));
        }

        for (const BinaryLabelRecV2& r : lrecs) {
            if (r.hash == 0u || r.len == 0u || r.offset >= hdr.arenaBytes) return false;
            if (static_cast<uint64_t>(r.offset) + static_cast<uint64_t>(r.len) >= hdr.arenaBytes) return false;
        }
        for (const BinarySubRecV2& r : srecs) {
            if (r.hash == 0u || r.len == 0u || r.offset >= hdr.arenaBytes) return false;
            if (static_cast<uint64_t>(r.offset) + static_cast<uint64_t>(r.len) >= hdr.arenaBytes) return false;
        }

        std::vector<EncLabelSlot> newEncLabels;
        size_t newEncLabelMask = 0u;
        if (!lrecs.empty()) {
            const size_t cap = nextPow2(lrecs.size() * 2u + 1u);
            newEncLabels.assign(cap, EncLabelSlot{});
            newEncLabelMask = cap - 1u;
            for (const BinaryLabelRecV2& r : lrecs) {
                size_t idx = (static_cast<size_t>(r.hash) * 2654435761u) & newEncLabelMask;
                while (newEncLabels[idx].hash != 0u) {
                    if (newEncLabels[idx].hash == r.hash) return false;
                    idx = (idx + 1u) & newEncLabelMask;
                }
                newEncLabels[idx] = EncLabelSlot{r.hash, r.offset, r.len};
            }
        }

        std::vector<EncSubSlot> newEncSubs;
        size_t newEncSubMask = 0u;
        if (!srecs.empty()) {
            const size_t cap = nextPow2(srecs.size() * 2u + 1u);
            newEncSubs.assign(cap, EncSubSlot{});
            newEncSubMask = cap - 1u;
            for (const BinarySubRecV2& r : srecs) {
                size_t idx = static_cast<size_t>(r.hash ^ (r.hash >> 32)) & newEncSubMask;
                while (newEncSubs[idx].hash != 0u) {
                    if (newEncSubs[idx].hash == r.hash) return false;
                    idx = (idx + 1u) & newEncSubMask;
                }
                newEncSubs[idx] = EncSubSlot{r.hash, r.offset, r.len};
            }
        }

        std::vector<uint8_t> newEncArena(hdr.arenaBytes);
        std::memcpy(newEncArena.data(), ciphertext.data() + static_cast<size_t>(indexBytes64), hdr.arenaBytes);

        auto newHotLabels = std::make_unique<HotLabelCache>();
        auto newHotSubs   = std::make_unique<HotSubCache>();
        std::string newBrand(brandSv);  // Pre-allocate before commit so state swap below is 100% noexcept!

        // Commit atomically (plaintext arena_ stays empty; 100% of dictionary stays encrypted in encArena_!).
        clearEncryptedRuntimeState();
        pendingLabels_.clear();
        pendingSubs_.clear();
        if (!arena_.empty()) crypto::secureZero(arena_.data(), arena_.size());
        arena_.clear();
        entries_.clear();
        labelTable_.clear();
        subTable_.clear();
        labelMask_  = 0u;
        subMask_    = 0u;
        labelCount_ = 0u;
        subCount_   = 0u;

        std::memcpy(encKey_, keys.encKey, sizeof(encKey_));
        std::memcpy(encNonce_, hdr.nonce, sizeof(encNonce_));
        encArena_         = std::move(newEncArena);
        encLabelTable_    = std::move(newEncLabels);
        encLabelMask_     = newEncLabelMask;
        encLabelCount_    = lrecs.size();
        encSubTable_      = std::move(newEncSubs);
        encSubMask_       = newEncSubMask;
        encSubCount_      = srecs.size();
        totalLabelCount_  = encLabelCount_;
        totalSubCount_    = encSubCount_;
        hotLabels_        = std::move(newHotLabels);
        hotSubs_          = std::move(newHotSubs);
        encryptedRuntime_ = true;
        loadedHostBound_  = hostBound;
        mode_             = ((hdr.reserved & 1u) != 0u) ? shaper::ShapingMode::Logical : shaper::ShapingMode::VisualRtl;
        loadedVersion_    = kPackVersionV2;
        loadedBrand_      = std::move(newBrand);
        finalized_        = true;
        return true;
    }

    return false;
}

// ---- Hot-Path Lookups (Plaintext Lock-Free Fast Path + Layer-2 On-Demand ChaCha20 Ring) -------
const SyntheticTextEntry* TextPack::findLabelEntry(uint32_t hash) const noexcept {
    if (!finalized_ || hash == 0u) return nullptr;

    // 1. Plaintext table (AVPK v1 / TSV / user TSV overrides layered in front of encrypted pack): lock-free!
    if (!labelTable_.empty()) {
        size_t idx = (static_cast<size_t>(hash) * 2654435761u) & labelMask_;
        for (;;) {
            const LabelSlot s = labelTable_[idx];
            if (s.hash == 0u) break;
            if (s.hash == hash) return &entries_[s.entryIdx];
            idx = (idx + 1u) & labelMask_;
        }
    }

    // 2. Layer-2 On-Demand Encrypted Pack lookup: immutable hash miss returns immediately with ZERO locks!
    if (!encryptedRuntime_ || encLabelTable_.empty() || !hotLabels_) return nullptr;
    EncLabelSlot rec{};
    {
        size_t idx = (static_cast<size_t>(hash) * 2654435761u) & encLabelMask_;
        for (;;) {
            const EncLabelSlot s = encLabelTable_[idx];
            if (s.hash == 0u) return nullptr;
            if (s.hash == hash) {
                rec = s;
                break;
            }
            idx = (idx + 1u) & encLabelMask_;
        }
    }

    // 2a. Fast shared-lock hot cache hit (concurrent readers run in parallel!).
    HotLabelCache& cache = *hotLabels_;
    AcquireSRWLockShared(&cache.lock);
    const int32_t hitSlot = cache.findSlotUnlocked(hash);
    if (hitSlot >= 0) {
        HotLabelCache::Slot& s = cache.slots[static_cast<size_t>(hitSlot)];
        s.ref.store(1u, std::memory_order_relaxed);
        const SyntheticTextEntry* e = &s.entry;
        ReleaseSRWLockShared(&cache.lock);
        return e;
    }
    ReleaseSRWLockShared(&cache.lock);

    // 2b. Cache miss: upgrade to exclusive lock, double-check, Clock+Quarantine decrypt!
    AcquireSRWLockExclusive(&cache.lock);
    const int32_t recheck = cache.findSlotUnlocked(hash);
    if (recheck >= 0) {
        HotLabelCache::Slot& s = cache.slots[static_cast<size_t>(recheck)];
        s.ref.store(1u, std::memory_order_relaxed);
        const SyntheticTextEntry* e = &s.entry;
        ReleaseSRWLockExclusive(&cache.lock);
        return e;
    }

    HotLabelCache::Slot& slot = cache.populateMissUnlocked(
        hash, encKey_, encNonce_, encArena_.data(), rec.offset, rec.len);
    const SyntheticTextEntry* result = &slot.entry;
    ReleaseSRWLockExclusive(&cache.lock);
    return result;
}

const char* TextPack::findLabelText(uint32_t hash) const noexcept {
    return loadEntryTextAcquire(findLabelEntry(hash));
}

bool TextPack::copyLabelText(uint32_t hash, char* dst, size_t dstCap, size_t& outLen) const noexcept {
    outLen = 0u;
    if (!finalized_ || hash == 0u || !dst || dstCap < 2u) return false;

    // 1. Plaintext table (lock-free)
    if (!labelTable_.empty()) {
        size_t idx = (static_cast<size_t>(hash) * 2654435761u) & labelMask_;
        for (;;) {
            const LabelSlot s = labelTable_[idx];
            if (s.hash == 0u) break;
            if (s.hash == hash) {
                const char* p = entries_[s.entryIdx].utf8Text;
                if (!p) return false;
                size_t pos = 0u;
                appendUtf8Safe(dst, dstCap, pos, std::string_view(p));
                dst[pos] = '\0';
                outLen = pos;
                return pos > 0u;
            }
            idx = (idx + 1u) & labelMask_;
        }
    }

    // 2. Encrypted runtime: copy strictly WHILE holding cache.lock!
    if (!encryptedRuntime_ || encLabelTable_.empty() || !hotLabels_) return false;
    EncLabelSlot rec{};
    {
        size_t idx = (static_cast<size_t>(hash) * 2654435761u) & encLabelMask_;
        for (;;) {
            const EncLabelSlot s = encLabelTable_[idx];
            if (s.hash == 0u) return false;
            if (s.hash == hash) {
                rec = s;
                break;
            }
            idx = (idx + 1u) & encLabelMask_;
        }
    }

    HotLabelCache& cache = *hotLabels_;
    AcquireSRWLockShared(&cache.lock);
    const int32_t hitSlot = cache.findSlotUnlocked(hash);
    if (hitSlot >= 0) {
        HotLabelCache::Slot& s = cache.slots[static_cast<size_t>(hitSlot)];
        s.ref.store(1u, std::memory_order_relaxed);
        const char* p = loadEntryTextAcquire(&s.entry);
        size_t pos = 0u;
        if (p) appendUtf8Safe(dst, dstCap, pos, std::string_view(p));
        dst[pos] = '\0';
        outLen = pos;
        ReleaseSRWLockShared(&cache.lock);
        return pos > 0u;
    }
    ReleaseSRWLockShared(&cache.lock);

    AcquireSRWLockExclusive(&cache.lock);
    const int32_t recheck = cache.findSlotUnlocked(hash);
    const char* p = nullptr;
    if (recheck >= 0) {
        HotLabelCache::Slot& s = cache.slots[static_cast<size_t>(recheck)];
        s.ref.store(1u, std::memory_order_relaxed);
        p = loadEntryTextAcquire(&s.entry);
    } else {
        HotLabelCache::Slot& slot = cache.populateMissUnlocked(
            hash, encKey_, encNonce_, encArena_.data(), rec.offset, rec.len);
        p = loadEntryTextAcquire(&slot.entry);
    }
    size_t pos = 0u;
    if (p) appendUtf8Safe(dst, dstCap, pos, std::string_view(p));
    dst[pos] = '\0';
    outLen = pos;
    ReleaseSRWLockExclusive(&cache.lock);
    return pos > 0u;
}

const char* TextPack::findSubtitleByHash(uint64_t hash64) const noexcept {
    if (!finalized_ || hash64 == 0u) return nullptr;

    // 1. Plaintext table (AVPK v1 / TSV / user TSV overrides): lock-free!
    if (!subTable_.empty()) {
        size_t idx = static_cast<size_t>(hash64 ^ (hash64 >> 32)) & subMask_;
        for (;;) {
            const SubSlot s = subTable_[idx];
            if (s.hash == 0u) break;
            if (s.hash == hash64) return arena_.data() + s.textOffset;
            idx = (idx + 1u) & subMask_;
        }
    }

    // 2. Layer-2 On-Demand Encrypted Subtitle lookup
    if (!encryptedRuntime_ || encSubTable_.empty() || !hotSubs_) return nullptr;
    EncSubSlot rec{};
    {
        size_t idx = static_cast<size_t>(hash64 ^ (hash64 >> 32)) & encSubMask_;
        for (;;) {
            const EncSubSlot s = encSubTable_[idx];
            if (s.hash == 0u) return nullptr;
            if (s.hash == hash64) {
                rec = s;
                break;
            }
            idx = (idx + 1u) & encSubMask_;
        }
    }

    HotSubCache& cache = *hotSubs_;
    AcquireSRWLockShared(&cache.lock);
    const int32_t hitSlot = cache.findSlotUnlocked(hash64);
    if (hitSlot >= 0) {
        HotSubCache::Slot& s = cache.slots[static_cast<size_t>(hitSlot)];
        s.ref.store(1u, std::memory_order_relaxed);
        const char* p = std::atomic_ref<const char*>(s.textPtr).load(std::memory_order_acquire);
        ReleaseSRWLockShared(&cache.lock);
        return p;
    }
    ReleaseSRWLockShared(&cache.lock);

    AcquireSRWLockExclusive(&cache.lock);
    const int32_t recheck = cache.findSlotUnlocked(hash64);
    if (recheck >= 0) {
        HotSubCache::Slot& s = cache.slots[static_cast<size_t>(recheck)];
        s.ref.store(1u, std::memory_order_relaxed);
        const char* p = std::atomic_ref<const char*>(s.textPtr).load(std::memory_order_acquire);
        ReleaseSRWLockExclusive(&cache.lock);
        return p;
    }

    const char* result = cache.populateMissUnlocked(
        hash64, encKey_, encNonce_, encArena_.data(), rec.offset, rec.len);
    ReleaseSRWLockExclusive(&cache.lock);
    return result;
}

bool TextPack::copySubtitleByHash(uint64_t hash64, char* dst, size_t dstCap, size_t& outLen) const noexcept {
    outLen = 0u;
    if (!finalized_ || hash64 == 0u || !dst || dstCap < 2u) return false;

    // 1. Plaintext table (lock-free)
    if (!subTable_.empty()) {
        size_t idx = static_cast<size_t>(hash64 ^ (hash64 >> 32)) & subMask_;
        for (;;) {
            const SubSlot s = subTable_[idx];
            if (s.hash == 0u) break;
            if (s.hash == hash64) {
                size_t pos = 0u;
                appendUtf8Safe(dst, dstCap, pos, std::string_view(arena_.data() + s.textOffset));
                dst[pos] = '\0';
                outLen = pos;
                return pos > 0u;
            }
            idx = (idx + 1u) & subMask_;
        }
    }

    // 2. Encrypted runtime: copy strictly WHILE holding cache.lock!
    if (!encryptedRuntime_ || encSubTable_.empty() || !hotSubs_) return false;
    EncSubSlot rec{};
    {
        size_t idx = static_cast<size_t>(hash64 ^ (hash64 >> 32)) & encSubMask_;
        for (;;) {
            const EncSubSlot s = encSubTable_[idx];
            if (s.hash == 0u) return false;
            if (s.hash == hash64) {
                rec = s;
                break;
            }
            idx = (idx + 1u) & encSubMask_;
        }
    }

    HotSubCache& cache = *hotSubs_;
    AcquireSRWLockShared(&cache.lock);
    const int32_t hitSlot = cache.findSlotUnlocked(hash64);
    if (hitSlot >= 0) {
        HotSubCache::Slot& s = cache.slots[static_cast<size_t>(hitSlot)];
        s.ref.store(1u, std::memory_order_relaxed);
        const char* p = std::atomic_ref<const char*>(s.textPtr).load(std::memory_order_acquire);
        size_t pos = 0u;
        if (p) appendUtf8Safe(dst, dstCap, pos, std::string_view(p));
        dst[pos] = '\0';
        outLen = pos;
        ReleaseSRWLockShared(&cache.lock);
        return pos > 0u;
    }
    ReleaseSRWLockShared(&cache.lock);

    AcquireSRWLockExclusive(&cache.lock);
    const int32_t recheck = cache.findSlotUnlocked(hash64);
    const char* p = nullptr;
    if (recheck >= 0) {
        HotSubCache::Slot& s = cache.slots[static_cast<size_t>(recheck)];
        s.ref.store(1u, std::memory_order_relaxed);
        p = std::atomic_ref<const char*>(s.textPtr).load(std::memory_order_acquire);
    } else {
        p = cache.populateMissUnlocked(hash64, encKey_, encNonce_, encArena_.data(), rec.offset, rec.len);
    }
    size_t pos = 0u;
    if (p) appendUtf8Safe(dst, dstCap, pos, std::string_view(p));
    dst[pos] = '\0';
    outLen = pos;
    ReleaseSRWLockExclusive(&cache.lock);
    return pos > 0u;
}

const char* TextPack::findSubtitleExact(std::string_view rawUtf8) const noexcept {
    if (rawUtf8.empty()) return nullptr;
    return findSubtitleByHash(fnv1a64(rawUtf8));
}

bool TextPack::formatSubtitleMatch(std::string_view rawSubtitle, char* dst, size_t dstCap) const noexcept {
    if (!finalized_ || !dst || dstCap < 2 || rawSubtitle.empty()) return false;

    // 1. Direct exact subtitle hit (copied strictly under lock when encrypted!).
    //    If exact hash misses, retry trimView(rawSubtitle): GTA VI's SpeechParse2/3 splits around
    //    ~sl:...~ / ~rp~ verbatim without trimming chunk edges (e.g., "True. "), whereas
    //    addSubtitle() and export_full_subtitles.py always trim keys before fnv1a64().
    size_t directLen = 0u;
    if (copySubtitleByHash(fnv1a64(rawSubtitle), dst, dstCap, directLen)) {
        return directLen > 0u;
    }
    const std::string_view trimmedRaw = trimView(rawSubtitle);
    if (trimmedRaw.empty()) return false;
    if (trimmedRaw.size() != rawSubtitle.size() &&
        copySubtitleByHash(fnv1a64(trimmedRaw), dst, dstCap, directLen)) {
        return directLen > 0u;
    }

    // 2. Speaker-prefixed dialogue line: "~HC_0x...~Speaker:~s~ Line" (or ":~S~")
    //    Limits aligned with reorderAlreadyArabicSpeakerLine: closeTag <= 48, speaker <= 128 bytes.
    const std::string_view speakerView = (rawSubtitle[0] == '~') ? rawSubtitle : trimmedRaw;
    if (speakerView[0] == '~') {
        const size_t closeTag = speakerView.find('~', 1);
        if (closeTag != std::string_view::npos && closeTag >= 2u && closeTag <= 48u) {
            const size_t spkStart = closeTag + 1u;
            const size_t spkMaxEnd = (std::min)(speakerView.size(), spkStart + 132u);  // up to 128B speaker + 4B ":~s~"
            size_t colon = std::string_view::npos;
            for (size_t k = spkStart; k + 4u <= spkMaxEnd; ++k) {
                if (speakerView[k] == '\n' || speakerView[k] == '\r') break;
                if (speakerView[k] == '~' && k + 2u < speakerView.size() &&
                    (speakerView[k + 1u] == 'n' || speakerView[k + 1u] == 'N') && speakerView[k + 2u] == '~') {
                    break;
                }
                if (speakerView[k] == ':' && speakerView[k + 1u] == '~' &&
                    (speakerView[k + 2u] == 's' || speakerView[k + 2u] == 'S') && speakerView[k + 3u] == '~') {
                    colon = k;
                    break;
                }
            }
            if (colon != std::string_view::npos && colon > spkStart && (colon - spkStart) <= 128u) {
                size_t linePos = colon + 4u;
                if (linePos < speakerView.size() && speakerView[linePos] == ' ') ++linePos;
                const std::string_view linePart = speakerView.substr(linePos);
                if (linePart.empty()) return false;

                // Copy subtitle body & optional Arabic speaker strictly under SRWLOCK, then wipe stack buffers!
                // If exact linePart misses, retry trimView(linePart) to match whitespace-padded speech chunks.
                char bodyBuf[2048]{};
                size_t bodyLen = 0u;
                bool matchedBody = copySubtitleByHash(fnv1a64(linePart), bodyBuf, sizeof(bodyBuf), bodyLen);
                if (!matchedBody) {
                    const std::string_view trimmedLine = trimView(linePart);
                    if (!trimmedLine.empty() && trimmedLine.size() != linePart.size()) {
                        matchedBody = copySubtitleByHash(fnv1a64(trimmedLine), bodyBuf, sizeof(bodyBuf), bodyLen);
                    }
                }
                if (!matchedBody) {
                    return false;
                }

                const std::string_view colorTag = speakerView.substr(0, closeTag + 1u);
                const std::string_view speakerEng = trimView(speakerView.substr(spkStart, colon - spkStart));
                char spkBuf[256]{};
                size_t spkLen = 0u;
                const bool hasSpeakerAr = copyLabelText(joaatLower(speakerEng), spkBuf, sizeof(spkBuf), spkLen);

                const std::string_view spk  = hasSpeakerAr ? std::string_view(spkBuf, spkLen) : speakerEng;
                const std::string_view body(bodyBuf, bodyLen);
                size_t pos = 0;
                if (mode_ == shaper::ShapingMode::Logical) {
                    // Logical mode (native Scaleform BiDi): "<color><spk>:~s~ <body>"
                    appendUtf8Safe(dst, dstCap, pos, colorTag);
                    appendUtf8Safe(dst, dstCap, pos, spk);
                    appendUtf8Safe(dst, dstCap, pos, ":~s~ ");
                    appendUtf8Safe(dst, dstCap, pos, body);
                } else {
                    // VisualRtl mode: place colored speaker at visual RIGHT of line 1:
                    //   "<line1> <color>:<spk>~s~<restOfLines>"
                    const size_t brk = findFirstLineBreak(body);
                    const std::string_view line1 = (brk == std::string_view::npos) ? body : body.substr(0, brk);
                    const std::string_view rest  = (brk == std::string_view::npos) ? std::string_view{} : body.substr(brk);
                    appendUtf8Safe(dst, dstCap, pos, line1);
                    appendUtf8Safe(dst, dstCap, pos, " ");
                    appendUtf8Safe(dst, dstCap, pos, colorTag);
                    appendUtf8Safe(dst, dstCap, pos, ":");
                    appendUtf8Safe(dst, dstCap, pos, spk);
                    appendUtf8Safe(dst, dstCap, pos, "~s~");
                    if (!rest.empty()) {
                        appendUtf8Safe(dst, dstCap, pos, rest);
                    }
                }
                dst[pos] = '\0';
                crypto::secureZero(bodyBuf, bodyLen);
                if (hasSpeakerAr) crypto::secureZero(spkBuf, spkLen);
                return pos > 0;
            }
        }
    }
    return false;
}

// ---- Bounded Lock-Free MPSC Harvester (Vyukov Ring, Drop-On-Full) -----------------------------
AsyncHarvester::~AsyncHarvester() {
    stop(false);
}

bool AsyncHarvester::start(const std::wstring& labelsOutPath, const std::wstring& subsOutPath) {
    if (running_.load(std::memory_order_acquire)) return true;
    labelsPath_ = labelsOutPath;
    subsPath_   = subsOutPath;

    if (!slots_) {
        slots_ = std::make_unique<Slot[]>(kCapacity);
    }
    for (size_t i = 0; i < kCapacity; ++i) {
        slots_[i].seq.store(i, std::memory_order_relaxed);
    }
    tail_.store(0, std::memory_order_relaxed);
    head_.store(0, std::memory_order_relaxed);
    stopReq_.store(false, std::memory_order_relaxed);

    wakeEvent_ = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!wakeEvent_) return false;

    running_.store(true, std::memory_order_release);
    worker_ = std::thread([this]() {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        workerLoop();
    });
    return true;
}

void AsyncHarvester::stop(bool fromDllDetach) {
    if (!running_.exchange(false, std::memory_order_seq_cst)) return;

    // Wait for all concurrent tryPush() callers to leave before stopping worker or freeing resources.
    if (!fromDllDetach) {
        while (inPush_.load(std::memory_order_seq_cst) > 0) {
            _mm_pause();
            SwitchToThread();
        }
    } else {
        LARGE_INTEGER freq{}, t0{}, now{};
        QueryPerformanceFrequency(&freq);
        QueryPerformanceCounter(&t0);
        const int64_t maxTicks = (freq.QuadPart > 0) ? (freq.QuadPart / 40) : 0;  // ~25 ms ceiling
        while (inPush_.load(std::memory_order_seq_cst) > 0) {
            _mm_pause();
            if (maxTicks > 0) {
                QueryPerformanceCounter(&now);
                if (now.QuadPart - t0.QuadPart >= maxTicks) break;
            }
        }
    }

    stopReq_.store(true, std::memory_order_release);
    if (wakeEvent_) SetEvent(wakeEvent_);
    if (!fromDllDetach) {
        if (worker_.joinable()) worker_.join();
        if (wakeEvent_) {
            CloseHandle(wakeEvent_);
            wakeEvent_ = nullptr;
        }
        slots_.reset();
    } else {
        if (worker_.joinable()) worker_.detach();
    }
}

bool AsyncHarvester::tryPush(Kind kind, uint64_t hash, const char* text) noexcept {
    struct PushGuard {
        std::atomic<int64_t>& ctr;
        explicit PushGuard(std::atomic<int64_t>& c) noexcept : ctr(c) {
            ctr.fetch_add(1, std::memory_order_seq_cst);
        }
        ~PushGuard() noexcept {
            ctr.fetch_sub(1, std::memory_order_release);
        }
    } guard(inPush_);

    if (!running_.load(std::memory_order_seq_cst) || !slots_ || hash == 0u) return false;

    constexpr size_t kMask = kCapacity - 1u;
    size_t pos = tail_.load(std::memory_order_relaxed);
    Slot* slot = nullptr;
    for (;;) {
        slot = &slots_[pos & kMask];
        const size_t seq = slot->seq.load(std::memory_order_acquire);
        const intptr_t diff = static_cast<intptr_t>(seq) - static_cast<intptr_t>(pos);
        if (diff == 0) {
            if (tail_.compare_exchange_weak(pos, pos + 1, std::memory_order_relaxed)) {
                break;
            }
        } else if (diff < 0) {
            // Queue is full: drop immediately so hot game thread NEVER stalls!
            dropped_.fetch_add(1u, std::memory_order_relaxed);
            return false;
        } else {
            pos = tail_.load(std::memory_order_relaxed);
        }
    }

    slot->kind = kind;
    slot->hash = hash;
    if (text && text[0] != '\0') {
        size_t n = 0;
        while (n + 1 < kTextCap && text[n] != '\0') {
            slot->text[n] = text[n];
            ++n;
        }
        slot->text[n] = '\0';
    } else {
        slot->text[0] = '\0';
    }

    slot->seq.store(pos + 1, std::memory_order_release);
    enqueued_.fetch_add(1u, std::memory_order_relaxed);
    if (wakeEvent_ && ((pos & 63u) == 0u || pos == head_.load(std::memory_order_relaxed))) {
        SetEvent(wakeEvent_);
    }
    return true;
}

bool AsyncHarvester::tryPop(Kind& outKind, uint64_t& outHash, std::string& outText) {
    constexpr size_t kMask = kCapacity - 1u;
    const size_t pos = head_.load(std::memory_order_relaxed);
    Slot& slot = slots_[pos & kMask];
    const size_t seq = slot.seq.load(std::memory_order_acquire);
    const intptr_t diff = static_cast<intptr_t>(seq) - static_cast<intptr_t>(pos + 1);
    if (diff != 0) return false;

    outKind = slot.kind;
    outHash = slot.hash;
    outText.assign(slot.text);
    slot.seq.store(pos + kCapacity, std::memory_order_release);
    head_.store(pos + 1, std::memory_order_relaxed);
    return true;
}

void AsyncHarvester::workerLoop() {
    std::unordered_set<uint64_t> seenLabels;
    std::unordered_set<uint64_t> seenSubs;
    seenLabels.reserve(2048);
    seenSubs.reserve(1024);

    // Pre-seed seen hashes from existing output files if present so restarts don't duplicate rows.
    auto preloadSeen = [](const std::wstring& path, std::unordered_set<uint64_t>& dst) {
        std::ifstream in(path, std::ios::binary);
        if (!in) return;
        std::string line;
        while (std::getline(in, line)) {
            const size_t tab = line.find('\t');
            if (tab == std::string::npos) continue;
            uint64_t h = 0u;
            if (parseHex64Strict(trimView(std::string_view(line).substr(0, tab)), h) && h != 0u) {
                dst.insert(h);
            }
        }
    };
    preloadSeen(labelsPath_, seenLabels);
    preloadSeen(subsPath_, seenSubs);

    std::string labelBatch;
    std::string subBatch;
    labelBatch.reserve(8192);
    subBatch.reserve(8192);

    auto flushBatches = [&]() {
        if (!labelBatch.empty() && !labelsPath_.empty()) {
            std::ofstream out(labelsPath_, std::ios::binary | std::ios::app);
            if (out) out.write(labelBatch.data(), static_cast<std::streamsize>(labelBatch.size()));
            labelBatch.clear();
        }
        if (!subBatch.empty() && !subsPath_.empty()) {
            std::ofstream out(subsPath_, std::ios::binary | std::ios::app);
            if (out) out.write(subBatch.data(), static_cast<std::streamsize>(subBatch.size()));
            subBatch.clear();
        }
    };

    for (;;) {
        if (wakeEvent_) {
            WaitForSingleObject(wakeEvent_, 250);
        }
        Kind kind{};
        uint64_t hash = 0u;
        std::string text;
        size_t drained = 0;
        while (tryPop(kind, hash, text)) {
            ++drained;
            if (kind == Kind::Label) {
                if (seenLabels.insert(hash).second) {
                    char hexBuf[24];
                    std::snprintf(hexBuf, sizeof(hexBuf), "0x%08X\t", static_cast<unsigned>(hash & 0xFFFFFFFFu));
                    labelBatch += hexBuf;
                    appendSanitizedTsvField(labelBatch, text);
                    labelBatch.push_back('\n');
                    written_.fetch_add(1u, std::memory_order_relaxed);
                }
            } else {
                if (seenSubs.insert(hash).second) {
                    char hexBuf[28];
                    std::snprintf(hexBuf, sizeof(hexBuf), "0x%016llX\t", static_cast<unsigned long long>(hash));
                    subBatch += hexBuf;
                    appendSanitizedTsvField(subBatch, text);
                    subBatch.push_back('\n');
                    written_.fetch_add(1u, std::memory_order_relaxed);
                }
            }
            if (labelBatch.size() >= 16384 || subBatch.size() >= 16384) {
                flushBatches();
            }
        }
        flushBatches();
        if (stopReq_.load(std::memory_order_acquire) && drained == 0) {
            break;
        }
    }
}

}  // namespace av
