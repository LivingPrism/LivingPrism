#pragma once
// ArabicVice - Zero-FPS O(1) Immutable Arabic Dictionary (TextPack) & Bounded Lock-Free Harvester
#include <windows.h>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <thread>
#include <vector>

#include "arabic_shaper.h"
#include "pack_crypto.h"

namespace av {

// ---- Hash Functions (Rockstar JOAAT32 & FNV-1a-64) --------------------------------------------
uint32_t joaatLower(std::string_view s) noexcept;
uint32_t joaatCaseSensitive(std::string_view s) noexcept;
uint64_t fnv1a64(std::string_view s) noexcept;

// Parses either "0x..." hex hash or label string (hashed with joaatLower). Returns 0 on invalid/empty.
uint32_t parseLabelKeyHash(std::string_view key) noexcept;

// ---- Synthetic ITextEntry Matching GTA VI 1.0.2.1 (CTextDatabase::FindEntry contract) ---------
// Binary-verified @ 0x0375D2A6..0x0375D2BF:
//   vtable[+0x08](entry, idx=0, uint8_t* recordOut) writes const char* to recordOut + 0x18, returns true.
struct SyntheticTextEntry {
    const void* const* vtable   = nullptr;
    const char*        utf8Text = nullptr;
    uint32_t           hash     = 0u;
    uint32_t           reserved = 0u;
};

// Returns the permanent static 16-slot ITextEntry vtable (slot 1 = getRecord, all others return 0).
const void* const* syntheticTextEntryVtable() noexcept;

// ---- Immutable O(1) Lookup Dictionary (Zero Locks, Zero Allocations on Hot Path) --------------
class TextPack {
public:
    TextPack();
    ~TextPack() noexcept;

    TextPack(const TextPack&) = delete;
    TextPack& operator=(const TextPack&) = delete;

    // Staging builders (called ONLY during startup before finalize() and before hooks are enabled).
    void setShapingMode(shaper::ShapingMode mode) noexcept { mode_ = mode; }
    shaper::ShapingMode shapingMode() const noexcept { return mode_; }

    void addLabel(uint32_t hash, std::string_view arabicUtf8,
                  shaper::ShapingMode mode = shaper::ShapingMode::VisualRtl,
                  bool stripDiacritics = false,
                  size_t wrapVisualCols = 0);
    void addLabelByName(std::string_view labelOrHex, std::string_view arabicUtf8,
                        shaper::ShapingMode mode = shaper::ShapingMode::VisualRtl,
                        bool stripDiacritics = false,
                        size_t wrapVisualCols = 0);
    void addSubtitle(std::string_view englishOrHex64, std::string_view arabicUtf8,
                     shaper::ShapingMode mode = shaper::ShapingMode::VisualRtl,
                     bool stripDiacritics = false,
                     size_t wrapVisualCols = 0);
    void addSpeakerName(std::string_view englishSpeaker, std::string_view arabicSpeaker);
    void addSpeakerName(std::string_view englishSpeaker, std::string_view arabicSpeaker,
                        shaper::ShapingMode mode);

    // Load TSV files ("key\tarabic_utf8[\tnotes]") into staging buffers.
    size_t loadLabelsTsvText(std::string_view tsvContent, shaper::ShapingMode mode,
                             bool stripDiacritics = false, size_t wrapVisualCols = 0);
    size_t loadSubtitlesTsvText(std::string_view tsvContent, shaper::ShapingMode mode,
                                bool stripDiacritics = false, size_t wrapVisualCols = 0);
    size_t loadLabelsTsvFile(const std::wstring& path, shaper::ShapingMode mode,
                             bool stripDiacritics = false, size_t wrapVisualCols = 0);
    size_t loadSubtitlesTsvFile(const std::wstring& path, shaper::ShapingMode mode,
                                bool stripDiacritics = false, size_t wrapVisualCols = 0);

    // Unfreezes a finalized/binary-loaded pack into pending buffers so TSV overrides can be layered
    // on top (last-write-wins) before re-finalizing. Call ONLY during startup before hooks activate!
    void unfinalizeForOverride();

    // Finalize into immutable open-addressed hash tables + fixed SyntheticTextEntry array + arena.
    void finalize();

    static constexpr const char* kDefaultBrand        = "By LivingPrism";
    static constexpr const char* kRequiredBrandPrefix = "By LivingPrism";

    // Compact binary pack cache (pre-shaped immutable dump for sub-millisecond startup).
    // saveBinary() writes legacy AVPK v1; saveBinaryEncrypted() writes authenticated encrypted AVPK v2
    // (ChaCha20 + HMAC-SHA256, tamper-bound to brand, random-access per-string RAM decryption,
    // optional LivingPrism host challenge-response binding via bindHost=true).
    // loadBinary() supports both v1 and v2 (fail-closed).
    bool saveBinary(const std::wstring& path) const;
    bool saveBinaryEncrypted(const std::wstring& path,
                             std::string_view brand = kDefaultBrand,
                             bool bindHost = false) const;
    bool loadBinary(const std::wstring& path,
                    crypto::HostHandshakeFn hostHandshakeOverride = nullptr);

    // ---- Hot-Path Lock-Free Lookups (~15 ns, 0 allocations, 0 locks) --------------------------
    const SyntheticTextEntry* findLabelEntry(uint32_t hash) const noexcept;
    const char* findLabelText(uint32_t hash) const noexcept;
    const char* findSubtitleExact(std::string_view rawUtf8) const noexcept;
    const char* findSubtitleByHash(uint64_t hash64) const noexcept;

    // Translates either a plain subtitle line or a "~HC_0x...~Speaker:~s~ Line" dialogue line into dst.
    // Returns true if translated and written to dst (NUL-terminated); false on miss.
    bool formatSubtitleMatch(std::string_view rawSubtitle, char* dst, size_t dstCap) const noexcept;

    size_t             labelCount() const noexcept { return encryptedRuntime_ ? totalLabelCount_ : labelCount_; }
    size_t             subtitleCount() const noexcept { return encryptedRuntime_ ? totalSubCount_ : subCount_; }
    size_t             arenaBytes() const noexcept { return encryptedRuntime_ ? (arena_.size() + encArena_.size()) : arena_.size(); }
    bool               isFinalized() const noexcept { return finalized_; }
    uint32_t           loadedVersion() const noexcept { return loadedVersion_; }
    const std::string& loadedBrand() const noexcept { return loadedBrand_; }
    bool               isRamEncrypted() const noexcept { return encryptedRuntime_; }
    bool               isHostBound() const noexcept { return loadedHostBound_; }
    size_t             encryptedArenaBytes() const noexcept { return encArena_.size(); }
    const uint8_t*     encryptedArenaData() const noexcept { return encArena_.data(); }
    uint64_t           onDemandDecryptCount() const noexcept;

private:
    struct PendingLabel {
        uint32_t    hash = 0u;
        std::string shaped;
    };
    struct PendingSub {
        uint64_t    hash = 0u;
        std::string shaped;
    };
    struct LabelSlot {
        uint32_t hash     = 0u;  // 0 = empty slot
        uint32_t entryIdx = 0u;
    };
    struct SubSlot {
        uint64_t hash       = 0u;  // 0 = empty slot
        uint32_t textOffset = 0u;
    };
    struct EncLabelSlot {
        uint32_t hash   = 0u;  // 0 = empty slot
        uint32_t offset = 0u;
        uint32_t len    = 0u;
    };
    struct EncSubSlot {
        uint64_t hash   = 0u;  // 0 = empty slot
        uint32_t offset = 0u;
        uint32_t len    = 0u;
    };
    struct HotLabelCache;
    struct HotSubCache;

    void clearEncryptedRuntimeState() noexcept;
    bool hasEncryptedLabelHash(uint32_t hash) const noexcept;
    bool hasEncryptedSubHash(uint64_t hash) const noexcept;
    bool copyLabelText(uint32_t hash, char* dst, size_t dstCap, size_t& outLen) const noexcept;
    bool copySubtitleByHash(uint64_t hash64, char* dst, size_t dstCap, size_t& outLen) const noexcept;

    std::vector<PendingLabel>       pendingLabels_;
    std::vector<PendingSub>         pendingSubs_;
    std::vector<char>               arena_;
    std::vector<SyntheticTextEntry> entries_;
    std::vector<LabelSlot>          labelTable_;
    std::vector<SubSlot>            subTable_;
    size_t                          labelMask_       = 0u;
    size_t                          subMask_         = 0u;
    size_t                          labelCount_      = 0u;
    size_t                          subCount_        = 0u;
    shaper::ShapingMode             mode_            = shaper::ShapingMode::VisualRtl;
    bool                            finalized_       = false;
    uint32_t                        loadedVersion_   = 0u;
    std::string                     loadedBrand_;

    // Layer-2 On-Demand Per-String RAM Decryption state (active ONLY for AVPK v2 packs).
    bool                            encryptedRuntime_ = false;
    bool                            loadedHostBound_  = false;
    uint8_t                         encKey_[32]{};
    uint8_t                         encNonce_[12]{};
    std::vector<uint8_t>            encArena_;
    std::vector<EncLabelSlot>       encLabelTable_;
    std::vector<EncSubSlot>         encSubTable_;
    size_t                          encLabelMask_     = 0u;
    size_t                          encSubMask_       = 0u;
    size_t                          encLabelCount_    = 0u;
    size_t                          encSubCount_      = 0u;
    size_t                          totalLabelCount_  = 0u;
    size_t                          totalSubCount_    = 0u;
    std::unique_ptr<HotLabelCache>  hotLabels_;
    std::unique_ptr<HotSubCache>    hotSubs_;
};

// ---- Bounded Lock-Free MPSC Harvester (Drop-On-Full, Zero Game-Thread I/O) --------------------
class AsyncHarvester {
public:
    static constexpr size_t kCapacity = 4096;  // Power of two
    static constexpr size_t kTextCap  = 4096;

    enum class Kind : uint8_t {
        Label    = 0,
        Subtitle = 1,
    };

    AsyncHarvester() = default;
    ~AsyncHarvester();

    AsyncHarvester(const AsyncHarvester&) = delete;
    AsyncHarvester& operator=(const AsyncHarvester&) = delete;

    // Starts the low-priority background writer thread.
    bool start(const std::wstring& labelsOutPath, const std::wstring& subsOutPath);

    // Stops & joins the writer thread. Pass fromDllDetach=true to avoid joining under loader lock.
    void stop(bool fromDllDetach = false);

    // Wait-free bounded enqueue for hot game threads. Drops immediately on full without blocking!
    bool tryPush(Kind kind, uint64_t hash, const char* text) noexcept;

    uint64_t enqueuedCount() const noexcept { return enqueued_.load(std::memory_order_relaxed); }
    uint64_t droppedCount() const noexcept  { return dropped_.load(std::memory_order_relaxed); }
    uint64_t writtenCount() const noexcept  { return written_.load(std::memory_order_relaxed); }

private:
    struct Slot {
        std::atomic<size_t> seq{0};
        uint64_t            hash = 0u;
        Kind                kind = Kind::Label;
        uint8_t             pad[7]{};
        char                text[kTextCap]{};
        uint8_t             padTail[40]{};  // Exact 4160B = 65 * 64B cache-line multiple, zero C4324
    };
    static_assert(sizeof(Slot) % 64u == 0u);

    void workerLoop();
    bool tryPop(Kind& outKind, uint64_t& outHash, std::string& outText);

    std::unique_ptr<Slot[]>     slots_;
    std::atomic<size_t>         tail_{0};
    uint8_t                     padTailHead_[56]{};
    std::atomic<size_t>         head_{0};
    uint8_t                     padHeadRest_[56]{};

    std::atomic<bool>     running_{false};
    std::atomic<bool>     stopReq_{false};
    std::atomic<int64_t>  inPush_{0};
    std::atomic<uint64_t> enqueued_{0};
    std::atomic<uint64_t> dropped_{0};
    std::atomic<uint64_t> written_{0};

    HANDLE                wakeEvent_ = nullptr;
    std::thread           worker_;
    std::wstring          labelsPath_;
    std::wstring          subsPath_;
};

}  // namespace av
