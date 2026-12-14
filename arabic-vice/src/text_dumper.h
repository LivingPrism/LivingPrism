#pragma once
// ArabicVice - Opt-In RAGE 9 g_TextMetaDataStore SwissTable Snapshot & Full-Game Streaming Dumper
// Binary-verified layout for GTA VI 1.0.2.1 (Build 1794606036, SizeOfImage=0x0B06D000).
// Strictly opt-in (DumpAllLoadedTables = 0 & DumpAllGameTables = 0 by default -> 0 overhead in normal play).
#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <fstream>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace av::dumper {

using LogFn = void(*)(const char* fmt, ...);

// Exact RAGE 9 ITextEntry::GetRecord (vtable[+0x08]) output layout (sizeof = 0x20).
struct RAGE9TextResult {
    uint16_t    meta[9]{};
    uint16_t    pad[3]{};
    const char* text = nullptr;  // +0x18
};
static_assert(sizeof(RAGE9TextResult) == 0x20);
static_assert(offsetof(RAGE9TextResult, text) == 0x18);

struct DumpStats {
    bool     ok                 = false;
    uint32_t poolCapacity       = 0u;
    uint32_t slotStride         = 0u;
    uint32_t loadedSlots        = 0u;
    size_t   totalEntries       = 0u;  // Occupied entries walked in this pass
    size_t   uniqueLabels       = 0u;  // Unique 32-bit label hashes across merged output
    size_t   mergedPairs        = 0u;  // Total unique (fileNameHash, labelHash) pairs written
    size_t   hashMismatchCount  = 0u;  // Integrity skips where (labelHash & 0x7F) != ctrl
    uint64_t elapsedMs          = 0u;
};

// Escapes \r -> \\r, \n -> \\n, \t -> \\t into a single-line TSV-safe UTF-8 field.
std::string escapeTsvField(const char* src, size_t len);

// Walks a verified RAGE 9 TextMetaDataStore (or mock in-memory store for unit tests),
// merges with any existing TSV entries at outTsvPath, and writes atomically via .tmp + MoveFileExW.
// Fail-closed: if expectedVtable != nullptr and *(void**)storePtr != expectedVtable, returns ok=false.
DumpStats dumpTextMetaDataStore(const void* storePtr,
                                const void* expectedVtable,
                                const std::wstring& outTsvPath,
                                LogFn logFn = nullptr,
                                uint32_t passIndex = 0u);

// Live GTA VI 1.0.2.1 convenience wrapper using gameBase + kRvaTextMetaDataStore / kRvaTextMetaDataStoreVtable.
DumpStats dumpAllLoadedTextTables(const uint8_t* gameBase,
                                  const std::wstring& outTsvPath,
                                  LogFn logFn = nullptr,
                                  uint32_t passIndex = 0u);

// ---- Strictly Opt-In Full-Game CStreaming GXT2 Dumper (DumpAllGameTables = 1) -----------------
// Binary-verified GTA VI 1.0.2.1 (Build 1794606036) calling conventions:
//   - CTextDB_ResolveStrIndex(uint32_t* outStrIndex, uint32_t assetHash) -> writes 0x0FFFFFFF on miss
//   - strRequest::Request(uint32_t* req, uint32_t strIndex, uint32_t flags)
//   - strRequest::HasLoaded(uint32_t* req) -> bool
//   - strRequest::Release(uint32_t* req) -> resets *req = 0x0FFFFFFF
//   - static CTextStore::GetSlotObject(uint32_t slotIdx) -> const void* pTextMap (direct, NOT pDef!)
struct StreamingRuntimeFns {
    using ResolveStrIndexFn = void        (__fastcall*)(uint32_t* outStrIndex, uint32_t assetHash);
    using StrRequestFn      = void        (__fastcall*)(uint32_t* req, uint32_t strIndex, uint32_t flags);
    using StrHasLoadedFn    = bool        (__fastcall*)(uint32_t* req);
    using StrReleaseFn      = void        (__fastcall*)(uint32_t* req);
    using GetSlotObjectFn   = const void* (__fastcall*)(uint32_t slotIdx);

    const uint32_t*       storeBaseIndexPtr       = nullptr;  // game + 0x0AB44388
    const uint32_t*       storePoolCapPtr         = nullptr;  // game + 0x0AB44380 + 0x44
    const uint32_t*       tableMapNumGroupsPtr    = nullptr;  // game + 0x0AB44488
    const uint8_t* const* tableMapGroupsPtr       = nullptr;  // game + 0x0AB44490
    const void*           textMetaDataStorePtr       = nullptr;  // game + 0x0AB44380 (optional; walked alongside g_TableNameMap)
    const void*           textMetaDataStoreVtable    = nullptr;  // game + 0x061CF6B0 (optional expected vtable)
    ResolveStrIndexFn     resolveStrIndex            = nullptr;  // game + 0x03758580
    StrRequestFn          request                    = nullptr;  // game + 0x04FEFC40
    StrHasLoadedFn        hasLoaded                  = nullptr;  // game + 0x04E7AC10
    StrReleaseFn          release                    = nullptr;  // game + 0x04FEFC30
    GetSlotObjectFn       getSlotObject              = nullptr;  // game + 0x004FFEF0
    const uint32_t*       mountedPacksCountPtr            = nullptr;  // game + 0x0AB4446C (optional; delta watch)
    const uint32_t*       tableMapCountPtr                = nullptr;  // game + 0x0AB4448C (optional; delta watch)
    bool                  textMetaDataStoreHasHashes      = false;    // true when textMetaDataStorePtr covers +0x80..+0x90 (hashNodes)
    bool                  textMetaDataStoreHasLiveHashes  = false;    // true when textMetaDataStorePtr covers +0xA0..+0xA4 (live hash count)

    bool valid() const noexcept {
        return storeBaseIndexPtr && storePoolCapPtr && tableMapNumGroupsPtr && tableMapGroupsPtr &&
               resolveStrIndex && request && hasLoaded && release && getSlotObject;
    }
};

// Binary-verified leading signatures of the 5 GTA VI 1.0.2.1 streaming/textdb helpers.
extern const uint8_t kSigResolveStrIndex[10];
extern const uint8_t kSigStrRequest[10];
extern const uint8_t kSigStrHasLoaded[10];
extern const uint8_t kSigStrRelease[10];
extern const uint8_t kSigGetSlotObject[10];

// Verifies PE fingerprint + all 5 helper signatures + store/map pointers (fail-closed).
bool resolveStreamingRuntime1021(const uint8_t* gameBase, StreamingRuntimeFns& outRt) noexcept;

struct FullDumpStats {
    size_t   tablesFound          = 0u;
    size_t   metaStoreTablesAdded = 0u;
    size_t   hashNodeTablesAdded  = 0u;
    size_t   unloadedSlotsQueued  = 0u;
    size_t   tablesDumped         = 0u;
    size_t   tablesRetried        = 0u;
    size_t   tablesSkipped        = 0u;
    size_t   totalRows            = 0u;
    size_t   preloadedRows        = 0u;
    size_t   uniqueHashes         = 0u;
    uint32_t deltaPasses          = 0u;
    uint32_t allocatedCount       = 0u;
    uint32_t hashNodeCount        = 0u;
    uint32_t liveHashCount        = 0u;
    uint32_t mountedPacksCount    = 0u;
    uint32_t tableNameMapCount    = 0u;
    uint64_t elapsedMs            = 0u;
    bool     finished             = false;
    bool     ok                   = false;
};

// Main-thread wave-based streaming dumper (16 tables/wave, bounded wave retries on timeout,
// dual enumeration of g_TableNameMap + g_TextMetaDataStore, guaranteed strRequest::Release cleanup).
class FullGameTableDumper {
public:
    static constexpr size_t   kWaveSize            = 16u;
    static constexpr uint32_t kWaveTimeoutTicks    = 150u;
    static constexpr uint64_t kWaveTimeoutMs       = 3000ull;
    static constexpr uint64_t kDefaultBootDelayMs  = 30000ull;
    static constexpr uint64_t kDefaultDeltaPollMs  = 2000ull;
    static constexpr uint8_t  kDefaultMaxRetries   = 2u;
    static constexpr uint32_t kInvalidStrIndex     = 0x0FFFFFFFu;

    enum class State : uint8_t {
        Idle = 0,
        WaitingBoot,
        StreamingWave,
        Done,
        Failed,
    };

    FullGameTableDumper() = default;
    ~FullGameTableDumper();

    FullGameTableDumper(const FullGameTableDumper&) = delete;
    FullGameTableDumper& operator=(const FullGameTableDumper&) = delete;

    // Configures the dumper; call once before ticking.
    bool init(const StreamingRuntimeFns& rt,
              const std::wstring& outTsvPath,
              LogFn logFn = nullptr,
              uint64_t minBootDelayMs = kDefaultBootDelayMs,
              uint64_t minTickIntervalMs = 20ull,
              uint8_t maxRetries = kDefaultMaxRetries);

    // Advances the state machine by at most one wave poll/transition. Must be called serialized from game thread.
    void tick(uint64_t nowMs);

    // Immediately releases all active strRequest handles and removes any incomplete .tmp file.
    void abortAndReleaseAll() noexcept;

    State state() const noexcept { return state_.load(std::memory_order_acquire); }
    bool  isFinished() const noexcept {
        const State s = state_.load(std::memory_order_acquire);
        return s == State::Done || s == State::Failed;
    }
    uint64_t initMs() const noexcept { return initMs_; }

    // True once post-boot delay has elapsed (or already streaming/watching deltas); safe before latching a thread.
    bool isBootDelayElapsed(uint64_t nowMs) const noexcept {
        const State s = state_.load(std::memory_order_acquire);
        if (s == State::StreamingWave || s == State::Done) return true;
        if (s != State::WaitingBoot || initMs_ == 0ull || nowMs < initMs_) return false;
        return (nowMs - initMs_) >= minBootDelayMs_;
    }

    // Cheap O(1) throttle check used in State::Done before polling growth counters for continuous delta re-scans.
    bool shouldPollDelta(uint64_t nowMs) const noexcept {
        if (state_.load(std::memory_order_acquire) != State::Done) return false;
        if (deltaPollIntervalMs_ == 0ull) return true;
        const uint64_t prev = lastDeltaCheckMs_.load(std::memory_order_relaxed);
        return (nowMs < prev) || ((nowMs - prev) >= deltaPollIntervalMs_);
    }

    // Latches ownerTid via CAS strictly AFTER isBootDelayElapsed(nowMs) so early boot/Scaleform threads
    // (t < minBootDelayMs_) can never steal ownership before 3D gameplay starts.
    bool tryClaimThread(uint64_t nowMs, uint32_t tid, std::atomic<uint32_t>& ownerTid) const noexcept {
        const State s = state_.load(std::memory_order_acquire);
        if (s == State::Idle || s == State::Failed || !isBootDelayElapsed(nowMs) || tid == 0u) return false;
        uint32_t expected = ownerTid.load(std::memory_order_acquire);
        if (expected == 0u) {
            if (!ownerTid.compare_exchange_strong(expected, tid, std::memory_order_acq_rel)) {
                return expected == tid;
            }
            return true;
        }
        return expected == tid;
    }
    const FullDumpStats& stats() const noexcept { return stats_; }

private:
    struct TableDesc {
        uint32_t tableNameHash = 0u;
        uint32_t assetHash     = 0u;
        uint32_t directSlotIdx = 0u;
        uint8_t  retryCount    = 0u;
        bool     fromMetaStore = false;
    };

    struct WaveSlot {
        TableDesc desc{};
        uint32_t  req       = kInvalidStrIndex;  // 4-byte RAGE 9 strRequest handle
        uint32_t  strIndex  = kInvalidStrIndex;
        uint32_t  slotIdx   = 0u;
        bool      active    = false;
        bool      requested = false;  // True ONLY when we called strRequest::Request and MUST call Release!
        bool      dumped    = false;
    };

    struct DiagCounts {
        uint32_t allocatedCount    = 0u;
        uint32_t hashNodeCount     = 0u;
        uint32_t liveHashCount     = 0u;
        uint32_t mountedPacksCount = 0u;
        uint32_t tableNameMapCount = 0u;
    };

    DiagCounts readDiagCounts() const noexcept;
    void preloadExistingCompleteTsv();
    bool openTmpWithExistingPrefix();
    bool beginEnumeration(uint64_t nowMs);
    bool tryBeginDeltaPass(uint64_t nowMs);
    bool enqueueExtraMetaStoreSlots(bool latchOnEmpty = true);
    void recordDumpedSlot(uint32_t slotIdx, uint32_t tableNameHash, uint32_t assetHash);
    void startNextWave(uint64_t nowMs);
    void pollCurrentWave(uint64_t nowMs);
    void finishAndCommit(uint64_t nowMs);
    size_t dumpSwissGroupsToStream(uint32_t tableNameHash, uint32_t assetHash, uint32_t numGroups, const uint8_t* groups);
    size_t dumpTextMapToStream(uint32_t tableNameHash, uint32_t assetHash, const void* pTextMap);
    void flushWriteBuf();

    StreamingRuntimeFns           rt_{};
    std::wstring                  outPath_;
    std::wstring                  tmpPath_;
    LogFn                         logFn_               = nullptr;
    std::atomic<State>            state_{State::Idle};
    std::atomic<uint64_t>         lastDeltaCheckMs_{0ull};
    uint64_t                      initMs_              = 0ull;
    uint64_t                      startEnumMs_         = 0ull;
    uint64_t                      lastTickMs_          = 0ull;
    uint64_t                      minBootDelayMs_      = kDefaultBootDelayMs;
    uint64_t                      minTickIntervalMs_   = 20ull;
    uint64_t                      deltaPollIntervalMs_ = kDefaultDeltaPollMs;
    uint8_t                       maxRetries_          = kDefaultMaxRetries;
    bool                          metaStoreScanned_    = false;
    bool                          preloadedOnce_       = false;
    uint32_t                      baseIndex_           = 0u;
    uint32_t                      poolCap_             = 0u;
    DiagCounts                    scannedDiag_{};
    uint32_t                      lastAllocatedCount_  = 0u;
    uint32_t                      lastHashNodeCount_   = 0u;
    uint32_t                      lastLiveHashCount_   = 0u;
    uint32_t                      lastMountedPacks_    = 0u;
    uint32_t                      lastTableMapCount_   = 0u;
    uint32_t                      waveTicks_           = 0u;
    uint64_t                      waveStartMs_         = 0ull;
    size_t                        waveCount_           = 0u;
    size_t                        cursor_              = 0u;
    std::vector<TableDesc>        queue_;
    std::array<WaveSlot, kWaveSize> wave_{};
    std::ofstream                 outFile_;
    std::string                   writeBuf_;
    std::unordered_set<uint32_t>  uniqueLabels_;
    std::unordered_map<uint32_t, uint32_t> dumpedSlotFileHash_;
    std::unordered_set<uint64_t>  dumpedTableAssets_;
    std::unordered_set<uint32_t>  dumpedAssetHashes_;
    FullDumpStats                 stats_{};
};

}  // namespace av::dumper
