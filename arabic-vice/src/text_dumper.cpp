// ArabicVice - Opt-In RAGE 9 g_TextMetaDataStore SwissTable Snapshot & Full-Game Streaming Dumper
#include "text_dumper.h"

#include <windows.h>

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <sstream>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "hooks.h"
#include "version.h"

namespace av::dumper {

// Binary-verified leading bytes in game_scarlett_master.exe (1.0.2.1 / TS 0x6AF783D4):
const uint8_t kSigResolveStrIndex[10] = {0x4C, 0x8B, 0x0D, 0x89, 0xBE, 0x3E, 0x07, 0x41, 0x89, 0xD0};
const uint8_t kSigStrRequest[10]      = {0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x30};
const uint8_t kSigStrHasLoaded[10]    = {0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x8B, 0x31, 0x89};
const uint8_t kSigStrRelease[10]      = {0xBA, 0xFF, 0xFF, 0xFF, 0x0F, 0x45, 0x31, 0xC0, 0xE9, 0x03};
const uint8_t kSigGetSlotObject[10]   = {0x56, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xCE, 0x48, 0x8D, 0x0D};

namespace {

constexpr uint32_t kMinStride        = 0x10u;
constexpr uint32_t kMaxStride        = 0x200u;
constexpr uint32_t kMaxPoolCapacity  = 65536u;
constexpr uint32_t kMaxSwissGroups   = 0x100000u;
constexpr size_t   kSwissGroupBytes  = 0x110u;   // 16 ctrl bytes + 16 * 16B {hash32, pad32, ptr64}
constexpr size_t   kTableGroupBytes  = 0xD0u;    // 16 ctrl bytes + 16 * 12B {tableHash, assetHash, activeIdx}
constexpr size_t   kMaxExtractedText = 8192u;

using GetRecordFn = uint8_t (__fastcall*)(void* entry, uint32_t idx, RAGE9TextResult* resOut);

// ---- Pure-POD SEH Leaf Helpers (strictly /EHsc safe: ZERO C++ destructors inside __try!) ------
struct StoreHeaderPOD {
    const uint8_t* poolBase      = nullptr;
    const uint8_t* allocatedBits = nullptr;
    uint32_t       slotStride    = 0u;
    uint32_t       poolCapacity  = 0u;
};

struct SlotMapPOD {
    uint32_t       fileNameHash = 0u;
    uint32_t       numGroups    = 0u;
    const uint8_t* groups       = nullptr;
};

struct TextMapHeaderPOD {
    uint32_t       numGroups = 0u;
    const uint8_t* groups    = nullptr;
};

struct SwissEntryPOD {
    uint32_t labelHash   = 0u;
    void*    pITextEntry = nullptr;
};

struct SwissGroupPOD {
    uint32_t      count               = 0u;
    uint32_t      hashMismatchSkipped = 0u;
    SwissEntryPOD entries[16]{};
};

struct TableNameSlotPOD {
    uint32_t tableNameHash = 0u;
    uint32_t assetHash     = 0u;
};

struct TableNameGroupPOD {
    uint32_t         count = 0u;
    TableNameSlotPOD entries[16]{};
};

__declspec(noinline)
bool readStoreHeaderSEH(const void* storePtr, const void* expectedVtable, StoreHeaderPOD* out) noexcept {
    if (!storePtr || !out || reinterpret_cast<uintptr_t>(storePtr) < 0x10000u) return false;
    *out = StoreHeaderPOD{};
    __try {
        const auto* base = static_cast<const uint8_t*>(storePtr);
        const void* vtbl = *reinterpret_cast<const void* const*>(base + 0x00);
        if (expectedVtable != nullptr && vtbl != expectedVtable) {
            return false;  // Fail-closed: unexpected store vtable!
        }
        const uint8_t* poolBase      = *reinterpret_cast<const uint8_t* const*>(base + 0x38);
        const uint32_t slotStride    = *reinterpret_cast<const uint32_t*>(base + 0x40);
        const uint32_t poolCapacity  = *reinterpret_cast<const uint32_t*>(base + 0x44);
        const uint8_t* allocatedBits = *reinterpret_cast<const uint8_t* const*>(base + 0x60);

        if (reinterpret_cast<uintptr_t>(poolBase) < 0x10000u ||
            reinterpret_cast<uintptr_t>(allocatedBits) < 0x10000u) {
            return false;
        }
        if (slotStride < kMinStride || slotStride > kMaxStride) return false;
        if (poolCapacity == 0u || poolCapacity > kMaxPoolCapacity) return false;

        out->poolBase      = poolBase;
        out->allocatedBits = allocatedBits;
        out->slotStride    = slotStride;
        out->poolCapacity  = poolCapacity;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out = StoreHeaderPOD{};
        return false;
    }
}

__declspec(noinline)
bool readSlotMapSEH(const StoreHeaderPOD* hdr, uint32_t slotIdx, SlotMapPOD* out) noexcept {
    if (!hdr || !out || slotIdx >= hdr->poolCapacity) return false;
    *out = SlotMapPOD{};
    __try {
        const uint8_t bitByte = hdr->allocatedBits[slotIdx >> 3];
        if ((bitByte & static_cast<uint8_t>(1u << (slotIdx & 7u))) == 0u) return false;

        const uint8_t* slot = hdr->poolBase + static_cast<size_t>(slotIdx) * static_cast<size_t>(hdr->slotStride);
        const uint8_t* pDef = *reinterpret_cast<const uint8_t* const*>(slot + 0x00);
        if (reinterpret_cast<uintptr_t>(pDef) < 0x10000u) return false;

        const uint32_t fileNameHash = *reinterpret_cast<const uint32_t*>(slot + 0x08);
        const uint8_t* pTextMap     = *reinterpret_cast<const uint8_t* const*>(pDef + 0x00);
        if (reinterpret_cast<uintptr_t>(pTextMap) < 0x10000u) return false;

        const uint32_t numGroups = *reinterpret_cast<const uint32_t*>(pTextMap + 0x00);
        const uint8_t* groups    = *reinterpret_cast<const uint8_t* const*>(pTextMap + 0x08);
        if (numGroups == 0u || numGroups > kMaxSwissGroups || (numGroups & (numGroups - 1u)) != 0u) {
            return false;
        }
        if (reinterpret_cast<uintptr_t>(groups) < 0x10000u) return false;

        out->fileNameHash = fileNameHash;
        out->numGroups    = numGroups;
        out->groups       = groups;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out = SlotMapPOD{};
        return false;
    }
}

__declspec(noinline)
bool readTextMapHeaderSEH(const void* pTextMap, TextMapHeaderPOD* out) noexcept {
    if (!pTextMap || !out || reinterpret_cast<uintptr_t>(pTextMap) < 0x10000u) return false;
    *out = TextMapHeaderPOD{};
    __try {
        const auto* base = static_cast<const uint8_t*>(pTextMap);
        const uint32_t numGroups = *reinterpret_cast<const uint32_t*>(base + 0x00);
        const uint8_t* groups    = *reinterpret_cast<const uint8_t* const*>(base + 0x08);
        if (numGroups == 0u || numGroups > kMaxSwissGroups || (numGroups & (numGroups - 1u)) != 0u) {
            return false;
        }
        if (reinterpret_cast<uintptr_t>(groups) < 0x10000u) return false;
        out->numGroups = numGroups;
        out->groups    = groups;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out = TextMapHeaderPOD{};
        return false;
    }
}

__declspec(noinline)
bool readSwissGroupSEH(const uint8_t* groups, uint32_t groupIdx, SwissGroupPOD* out) noexcept {
    if (!groups || !out) return false;
    out->count = 0u;
    out->hashMismatchSkipped = 0u;
    __try {
        const uint8_t* grp = groups + static_cast<size_t>(groupIdx) * kSwissGroupBytes;
        for (uint32_t j = 0u; j < 16u; ++j) {
            const uint8_t ctrl = grp[j];
            if ((ctrl & 0x80u) != 0u) continue;  // Empty (0x80) or deleted (0xFE)

            const uint8_t* ent = grp + 0x10u + static_cast<size_t>(j) * 0x10u;
            const uint32_t labelHash = *reinterpret_cast<const uint32_t*>(ent + 0x00);
            if ((labelHash & 0x7Fu) != ctrl) {
                ++out->hashMismatchSkipped;
                continue;  // SwissTable H2 integrity mismatch -> skip safely
            }
            void* pEntry = *reinterpret_cast<void* const*>(ent + 0x08);
            if (reinterpret_cast<uintptr_t>(pEntry) < 0x10000u) continue;

            out->entries[out->count].labelHash   = labelHash;
            out->entries[out->count].pITextEntry = pEntry;
            ++out->count;
        }
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        out->count = 0u;
        return false;
    }
}

__declspec(noinline)
bool extractTextEntryToBufSEH(void* pITextEntry, char* outBuf, size_t outCap, size_t* outLen) noexcept {
    if (!pITextEntry || !outBuf || outCap < 2u || !outLen) return false;
    outBuf[0] = '\0';
    *outLen = 0u;
    if (reinterpret_cast<uintptr_t>(pITextEntry) < 0x10000u) return false;
    __try {
        void* const* vtbl = *reinterpret_cast<void* const* const*>(pITextEntry);
        if (reinterpret_cast<uintptr_t>(vtbl) < 0x10000u) return false;
        auto fn = reinterpret_cast<GetRecordFn>(vtbl[1]);
        if (reinterpret_cast<uintptr_t>(fn) < 0x10000u) return false;

        alignas(16) RAGE9TextResult res{};
        if (fn(pITextEntry, 0u, &res) == 0u) return false;
        if (reinterpret_cast<uintptr_t>(res.text) < 0x10000u) return false;

        size_t n = 0u;
        while (n + 1u < outCap) {
            const char c = res.text[n];
            outBuf[n] = c;
            if (c == '\0') {
                *outLen = n;
                return true;
            }
            ++n;
        }
        outBuf[outCap - 1u] = '\0';
        *outLen = outCap - 1u;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        outBuf[0] = '\0';
        *outLen = 0u;
        return false;
    }
}

// ---- Pure-POD SEH Helpers for Full-Game g_TableNameMap + CStreaming Calls ---------------------
__declspec(noinline)
bool readTableNameMapHeaderSEH(const uint32_t* numGroupsPtr, const uint8_t* const* groupsPtr,
                               const uint32_t* baseIndexPtr, const uint32_t* poolCapPtr,
                               uint32_t* outNumGroups, const uint8_t** outGroups,
                               uint32_t* outBaseIndex, uint32_t* outPoolCap) noexcept {
    if (!numGroupsPtr || !groupsPtr || !baseIndexPtr || !poolCapPtr ||
        !outNumGroups || !outGroups || !outBaseIndex || !outPoolCap) {
        return false;
    }
    *outNumGroups = 0u;
    *outGroups    = nullptr;
    *outBaseIndex = 0u;
    *outPoolCap   = 0u;
    __try {
        const uint32_t ng = *numGroupsPtr;
        const uint8_t* gp = *groupsPtr;
        const uint32_t bi = *baseIndexPtr;
        const uint32_t pc = *poolCapPtr;
        if (ng == 0u || ng > kMaxSwissGroups || (ng & (ng - 1u)) != 0u) return false;
        if (reinterpret_cast<uintptr_t>(gp) < 0x10000u) return false;
        if (pc == 0u || pc > kMaxPoolCapacity) return false;
        *outNumGroups = ng;
        *outGroups    = gp;
        *outBaseIndex = bi;
        *outPoolCap   = pc;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outNumGroups = 0u;
        *outGroups    = nullptr;
        *outPoolCap   = 0u;
        return false;
    }
}

__declspec(noinline)
bool readTableNameGroupSEH(const uint8_t* groups, uint32_t groupIdx, TableNameGroupPOD* out) noexcept {
    if (!groups || !out) return false;
    out->count = 0u;
    __try {
        const uint8_t* grp = groups + static_cast<size_t>(groupIdx) * kTableGroupBytes;
        for (uint32_t s = 0u; s < 16u; ++s) {
            const uint8_t ctrl = grp[s];
            if ((ctrl & 0x80u) != 0u) continue;
            const uint8_t* slot = grp + 0x10u + static_cast<size_t>(s) * 0x0Cu;
            const uint32_t tableHash = *reinterpret_cast<const uint32_t*>(slot + 0x00);
            if ((tableHash & 0x7Fu) != ctrl) continue;  // Binary-verified @ 0x03758DB1: H2 == tableHash & 0x7F
            const uint32_t assetHash = *reinterpret_cast<const uint32_t*>(slot + 0x04);
            if (assetHash == 0u) continue;
            out->entries[out->count].tableNameHash = tableHash;
            out->entries[out->count].assetHash     = assetHash;
            ++out->count;
        }
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        out->count = 0u;
        return false;
    }
}

__declspec(noinline)
bool callResolveStrIndexSEH(StreamingRuntimeFns::ResolveStrIndexFn fn, uint32_t assetHash, uint32_t* outIdx) noexcept {
    if (!fn || !outIdx) return false;
    *outIdx = FullGameTableDumper::kInvalidStrIndex;
    __try {
        fn(outIdx, assetHash);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outIdx = FullGameTableDumper::kInvalidStrIndex;
        return false;
    }
}

__declspec(noinline)
bool callStrRequestSEH(StreamingRuntimeFns::StrRequestFn fn, uint32_t* req, uint32_t strIndex) noexcept {
    if (!fn || !req) return false;
    __try {
        fn(req, strIndex, 0u);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

__declspec(noinline)
bool callStrHasLoadedSEH(StreamingRuntimeFns::StrHasLoadedFn fn, uint32_t* req, bool* outLoaded) noexcept {
    if (!fn || !req || !outLoaded) return false;
    *outLoaded = false;
    __try {
        *outLoaded = fn(req);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outLoaded = false;
        return false;
    }
}

__declspec(noinline)
void callStrReleaseSEH(StreamingRuntimeFns::StrReleaseFn fn, uint32_t* req) noexcept {
    if (!fn || !req) return;
    __try {
        fn(req);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *req = FullGameTableDumper::kInvalidStrIndex;
    }
}

__declspec(noinline)
const void* callGetSlotObjectSEH(StreamingRuntimeFns::GetSlotObjectFn fn, uint32_t slotIdx) noexcept {
    if (!fn) return nullptr;
    __try {
        return fn(slotIdx);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return nullptr;
    }
}

// ---- Multi-Pass Preload Helper ----------------------------------------------------------------
bool parseHex32(std::string_view s, uint32_t& out) noexcept {
    if (s.size() < 3 || s[0] != '0' || (s[1] != 'x' && s[1] != 'X')) return false;
    uint32_t v = 0u;
    size_t digits = 0;
    for (size_t i = 2; i < s.size(); ++i) {
        const char c = s[i];
        uint32_t d = 0u;
        if (c >= '0' && c <= '9')      d = static_cast<uint32_t>(c - '0');
        else if (c >= 'a' && c <= 'f') d = static_cast<uint32_t>(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') d = static_cast<uint32_t>(c - 'A' + 10);
        else return false;
        if (digits >= 8) return false;
        v = (v << 4) | d;
        ++digits;
    }
    if (digits == 0) return false;
    out = v;
    return true;
}

inline uint64_t makePairKey(uint32_t fileHash, uint32_t labelHash) noexcept {
    return (static_cast<uint64_t>(fileHash) << 32) | static_cast<uint64_t>(labelHash);
}

void preloadExistingTsv(const std::wstring& path,
                        std::unordered_map<uint64_t, std::string>& merged) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return;
    std::string line;
    while (std::getline(in, line)) {
        if (!line.empty() && line.back() == '\r') line.pop_back();
        if (line.empty() || line.front() == '#') continue;
        const size_t t1 = line.find('\t');
        if (t1 == std::string::npos) continue;
        const size_t t2 = line.find('\t', t1 + 1);
        if (t2 == std::string::npos) continue;

        uint32_t fileH = 0u, labelH = 0u;
        if (!parseHex32(std::string_view(line).substr(0, t1), fileH)) continue;
        if (!parseHex32(std::string_view(line).substr(t1 + 1, t2 - t1 - 1), labelH)) continue;
        merged.emplace(makePairKey(fileH, labelH), line.substr(t2 + 1));
    }
}

bool writeMergedTsvAtomic(const std::wstring& path,
                          const std::unordered_map<uint64_t, std::string>& merged) {
    if (path.empty()) return false;
    std::vector<uint64_t> keys;
    keys.reserve(merged.size());
    for (const auto& kv : merged) keys.push_back(kv.first);
    std::sort(keys.begin(), keys.end());

    const std::wstring tmpPath = path + L".tmp";
    {
        std::ofstream out(tmpPath, std::ios::binary | std::ios::trunc);
        if (!out) return false;

        std::string buf;
        buf.reserve(65536);
        char hdr[32];
        for (uint64_t k : keys) {
            const uint32_t fileH  = static_cast<uint32_t>(k >> 32);
            const uint32_t labelH = static_cast<uint32_t>(k & 0xFFFFFFFFu);
            const auto it = merged.find(k);
            if (it == merged.end()) continue;

            std::snprintf(hdr, sizeof(hdr), "0x%08X\t0x%08X\t", fileH, labelH);
            buf += hdr;
            buf += it->second;
            buf.push_back('\n');

            if (buf.size() >= 65536) {
                out.write(buf.data(), static_cast<std::streamsize>(buf.size()));
                buf.clear();
            }
        }
        if (!buf.empty()) {
            out.write(buf.data(), static_cast<std::streamsize>(buf.size()));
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

}  // namespace

std::string escapeTsvField(const char* src, size_t len) {
    std::string out;
    if (!src || len == 0) return out;
    out.reserve(len + 8);
    for (size_t i = 0; i < len; ++i) {
        const char c = src[i];
        if (c == '\r')      { out += "\\r"; }
        else if (c == '\n') { out += "\\n"; }
        else if (c == '\t') { out += "\\t"; }
        else                { out.push_back(c); }
    }
    return out;
}

DumpStats dumpTextMetaDataStore(const void* storePtr,
                                const void* expectedVtable,
                                const std::wstring& outTsvPath,
                                LogFn logFn,
                                uint32_t passIndex) {
    DumpStats st{};
    const uint64_t t0 = GetTickCount64();

    StoreHeaderPOD hdr{};
    if (!readStoreHeaderSEH(storePtr, expectedVtable, &hdr)) {
        if (logFn) {
            logFn("[TextDump] pass=%u ABORT: TextMetaDataStore header/vtable check failed (store=%p, expectedVt=%p)",
                  passIndex, storePtr, expectedVtable);
        }
        return st;
    }

    st.poolCapacity = hdr.poolCapacity;
    st.slotStride   = hdr.slotStride;

    try {
        std::unordered_map<uint64_t, std::string> merged;
        merged.reserve(16384);
        preloadExistingTsv(outTsvPath, merged);

        char textBuf[kMaxExtractedText]{};
        SwissGroupPOD grp{};

        for (uint32_t slotIdx = 0u; slotIdx < hdr.poolCapacity; ++slotIdx) {
            SlotMapPOD sm{};
            if (!readSlotMapSEH(&hdr, slotIdx, &sm)) continue;
            ++st.loadedSlots;

            for (uint32_t g = 0u; g < sm.numGroups; ++g) {
                if (!readSwissGroupSEH(sm.groups, g, &grp)) break;
                st.hashMismatchCount += grp.hashMismatchSkipped;

                for (uint32_t k = 0u; k < grp.count; ++k) {
                    const uint32_t labelH = grp.entries[k].labelHash;
                    const uint64_t pairKey = makePairKey(sm.fileNameHash, labelH);
                    ++st.totalEntries;

                    if (merged.find(pairKey) != merged.end()) continue;

                    size_t textLen = 0u;
                    if (extractTextEntryToBufSEH(grp.entries[k].pITextEntry, textBuf, sizeof(textBuf), &textLen)) {
                        merged.emplace(pairKey, escapeTsvField(textBuf, textLen));
                    }
                }
            }
        }

        std::unordered_set<uint32_t> uniqLabels;
        uniqLabels.reserve(merged.size());
        for (const auto& kv : merged) {
            uniqLabels.insert(static_cast<uint32_t>(kv.first & 0xFFFFFFFFu));
        }

        st.mergedPairs  = merged.size();
        st.uniqueLabels = uniqLabels.size();
        st.ok           = writeMergedTsvAtomic(outTsvPath, merged);
        st.elapsedMs    = GetTickCount64() - t0;

        if (logFn) {
            logFn("[TextDump] pass=%u ok=%d poolCap=%u stride=0x%X loadedSlots=%u entries=%zu uniqueLabels=%zu mergedPairs=%zu mismatches=%zu elapsed=%llums",
                  passIndex, st.ok ? 1 : 0, st.poolCapacity, st.slotStride, st.loadedSlots,
                  st.totalEntries, st.uniqueLabels, st.mergedPairs, st.hashMismatchCount,
                  static_cast<unsigned long long>(st.elapsedMs));
        }
    } catch (...) {
        st.ok = false;
        st.elapsedMs = GetTickCount64() - t0;
    }

    return st;
}

DumpStats dumpAllLoadedTextTables(const uint8_t* gameBase,
                                  const std::wstring& outTsvPath,
                                  LogFn logFn,
                                  uint32_t passIndex) {
    DumpStats st{};
    const uintptr_t baseAddr = reinterpret_cast<uintptr_t>(gameBase);
    if (!gameBase || baseAddr > UINTPTR_MAX - kRvaTextMetaDataStore) {
        if (logFn) logFn("[TextDump] pass=%u ABORT: invalid gameBase", passIndex);
        return st;
    }
    const void* storePtr       = gameBase + kRvaTextMetaDataStore;
    const void* expectedVtable = gameBase + kRvaTextMetaDataStoreVtable;
    return dumpTextMetaDataStore(storePtr, expectedVtable, outTsvPath, logFn, passIndex);
}

// ---- Full-Game Streaming Runtime Resolver (Fail-Closed) ---------------------------------------
bool resolveStreamingRuntime1021(const uint8_t* gameBase, StreamingRuntimeFns& outRt) noexcept {
    outRt = StreamingRuntimeFns{};
    const uintptr_t baseAddr = reinterpret_cast<uintptr_t>(gameBase);
    if (!gameBase || baseAddr > UINTPTR_MAX - kRvaTableNameMapPtr) return false;
    if (!hooks::matchGamePe1021(gameBase)) return false;

    const uint8_t* pRes  = gameBase + kRvaResolveStrIndex;
    const uint8_t* pReq  = gameBase + kRvaStrRequestRequest;
    const uint8_t* pHas  = gameBase + kRvaStrRequestHasLoaded;
    const uint8_t* pRel  = gameBase + kRvaStrRequestRelease;
    const uint8_t* pGet  = gameBase + kRvaGetSlotObject;

    if (!hooks::readablePtr(pRes, sizeof(kSigResolveStrIndex)) ||
        !hooks::readablePtr(pReq, sizeof(kSigStrRequest)) ||
        !hooks::readablePtr(pHas, sizeof(kSigStrHasLoaded)) ||
        !hooks::readablePtr(pRel, sizeof(kSigStrRelease)) ||
        !hooks::readablePtr(pGet, sizeof(kSigGetSlotObject))) {
        return false;
    }
    if (std::memcmp(pRes, kSigResolveStrIndex, sizeof(kSigResolveStrIndex)) != 0 ||
        std::memcmp(pReq, kSigStrRequest,      sizeof(kSigStrRequest)) != 0 ||
        std::memcmp(pHas, kSigStrHasLoaded,    sizeof(kSigStrHasLoaded)) != 0 ||
        std::memcmp(pRel, kSigStrRelease,      sizeof(kSigStrRelease)) != 0 ||
        std::memcmp(pGet, kSigGetSlotObject,   sizeof(kSigGetSlotObject)) != 0) {
        return false;
    }

    const uint8_t* pBaseIdx = gameBase + kRvaTextStoreBaseIndex;
    const uint8_t* pPoolCap = gameBase + kRvaTextMetaDataStore + 0x44u;
    const uint8_t* pMapCnt  = gameBase + kRvaTableNameMapGroups;
    const uint8_t* pMapPtr  = gameBase + kRvaTableNameMapPtr;
    if (!hooks::readablePtr(pBaseIdx, sizeof(uint32_t)) ||
        !hooks::readablePtr(pPoolCap, sizeof(uint32_t)) ||
        !hooks::readablePtr(pMapCnt,  sizeof(uint32_t)) ||
        !hooks::readablePtr(pMapPtr,  sizeof(void*))) {
        return false;
    }

    const uint8_t* pStore   = gameBase + kRvaTextMetaDataStore;
    const uint8_t* pStoreVt = gameBase + kRvaTextMetaDataStoreVtable;

    outRt.storeBaseIndexPtr       = reinterpret_cast<const uint32_t*>(pBaseIdx);
    outRt.storePoolCapPtr         = reinterpret_cast<const uint32_t*>(pPoolCap);
    outRt.tableMapNumGroupsPtr    = reinterpret_cast<const uint32_t*>(pMapCnt);
    outRt.tableMapGroupsPtr       = reinterpret_cast<const uint8_t* const*>(pMapPtr);
    if (hooks::readablePtr(pStore, 0x68u) && hooks::readablePtr(pStoreVt, sizeof(void*))) {
        outRt.textMetaDataStorePtr    = pStore;
        outRt.textMetaDataStoreVtable = pStoreVt;
    }
    outRt.resolveStrIndex         = reinterpret_cast<StreamingRuntimeFns::ResolveStrIndexFn>(const_cast<uint8_t*>(pRes));
    outRt.request                 = reinterpret_cast<StreamingRuntimeFns::StrRequestFn>(const_cast<uint8_t*>(pReq));
    outRt.hasLoaded               = reinterpret_cast<StreamingRuntimeFns::StrHasLoadedFn>(const_cast<uint8_t*>(pHas));
    outRt.release                 = reinterpret_cast<StreamingRuntimeFns::StrReleaseFn>(const_cast<uint8_t*>(pRel));
    outRt.getSlotObject           = reinterpret_cast<StreamingRuntimeFns::GetSlotObjectFn>(const_cast<uint8_t*>(pGet));
    return true;
}

// ---- FullGameTableDumper State Machine --------------------------------------------------------
FullGameTableDumper::~FullGameTableDumper() {
    abortAndReleaseAll();
}

bool FullGameTableDumper::init(const StreamingRuntimeFns& rt,
                               const std::wstring& outTsvPath,
                               LogFn logFn,
                               uint64_t minBootDelayMs,
                               uint64_t minTickIntervalMs,
                               uint8_t maxRetries) {
    abortAndReleaseAll();
    if (!rt.valid() || outTsvPath.empty()) {
        state_.store(State::Failed, std::memory_order_release);
        return false;
    }
    rt_                = rt;
    outPath_           = outTsvPath;
    tmpPath_           = outTsvPath + L".tmp";
    logFn_             = logFn;
    minBootDelayMs_    = minBootDelayMs;
    minTickIntervalMs_ = minTickIntervalMs;
    maxRetries_        = maxRetries;
    metaStoreScanned_  = false;
    initMs_            = GetTickCount64();
    lastTickMs_        = 0ull;
    baseIndex_         = 0u;
    poolCap_           = 0u;
    cursor_            = 0u;
    waveCount_         = 0u;
    waveTicks_         = 0u;
    stats_             = FullDumpStats{};
    queue_.clear();
    uniqueLabels_.clear();
    dumpedSlots_.clear();
    writeBuf_.clear();
    state_.store(State::WaitingBoot, std::memory_order_release);
    if (logFn_) {
        logFn_("[FullGameDump] Armed (waiting %llums post-world-load before enumerating g_TableNameMap + g_TextMetaDataStore, maxRetries=%u)",
               static_cast<unsigned long long>(minBootDelayMs_), static_cast<unsigned>(maxRetries_));
    }
    return true;
}

void FullGameTableDumper::abortAndReleaseAll() noexcept {
    for (WaveSlot& ws : wave_) {
        if (ws.requested && rt_.release) {
            callStrReleaseSEH(rt_.release, &ws.req);
        }
        ws.active    = false;
        ws.requested = false;
        ws.dumped    = false;
        ws.req       = kInvalidStrIndex;
    }
    try {
        if (outFile_.is_open()) {
            outFile_.close();
            if (!tmpPath_.empty()) DeleteFileW(tmpPath_.c_str());
        }
    } catch (...) {}
    const State cur = state_.load(std::memory_order_acquire);
    if (cur == State::WaitingBoot || cur == State::StreamingWave) {
        state_.store(State::Failed, std::memory_order_release);
    }
}

void FullGameTableDumper::flushWriteBuf() {
    if (!writeBuf_.empty() && outFile_.is_open()) {
        outFile_.write(writeBuf_.data(), static_cast<std::streamsize>(writeBuf_.size()));
        writeBuf_.clear();
    }
}

size_t FullGameTableDumper::dumpSwissGroupsToStream(uint32_t tableNameHash, uint32_t assetHash,
                                                    uint32_t numGroups, const uint8_t* groups) {
    if (numGroups == 0u || !groups) return 0u;

    size_t rows = 0u;
    char textBuf[kMaxExtractedText]{};
    char prefixBuf[48]{};
    SwissGroupPOD grp{};

    for (uint32_t g = 0u; g < numGroups; ++g) {
        if (!readSwissGroupSEH(groups, g, &grp)) break;
        for (uint32_t k = 0u; k < grp.count; ++k) {
            size_t textLen = 0u;
            if (!extractTextEntryToBufSEH(grp.entries[k].pITextEntry, textBuf, sizeof(textBuf), &textLen)) {
                continue;
            }
            const uint32_t labelH = grp.entries[k].labelHash;
            uniqueLabels_.insert(labelH);
            std::snprintf(prefixBuf, sizeof(prefixBuf), "0x%08X\t0x%08X\t0x%08X\t",
                          tableNameHash, assetHash, labelH);
            writeBuf_ += prefixBuf;
            writeBuf_ += escapeTsvField(textBuf, textLen);
            writeBuf_.push_back('\n');
            ++rows;
            if (writeBuf_.size() >= 65536u) flushWriteBuf();
        }
    }
    return rows;
}

size_t FullGameTableDumper::dumpTextMapToStream(uint32_t tableNameHash, uint32_t assetHash, const void* pTextMap) {
    TextMapHeaderPOD hdr{};
    if (!readTextMapHeaderSEH(pTextMap, &hdr)) return 0u;
    return dumpSwissGroupsToStream(tableNameHash, assetHash, hdr.numGroups, hdr.groups);
}

bool FullGameTableDumper::beginEnumeration(uint64_t nowMs) {
    uint32_t numGroups = 0u;
    const uint8_t* groups = nullptr;
    uint32_t baseIdx = 0u;
    uint32_t poolCap = 0u;
    if (!readTableNameMapHeaderSEH(rt_.tableMapNumGroupsPtr, rt_.tableMapGroupsPtr,
                                   rt_.storeBaseIndexPtr, rt_.storePoolCapPtr,
                                   &numGroups, &groups, &baseIdx, &poolCap)) {
        return false;  // Not ready yet
    }

    baseIndex_ = baseIdx;
    poolCap_   = poolCap;
    startEnumMs_ = nowMs;
    queue_.clear();
    std::unordered_set<uint64_t> seenTables;
    seenTables.reserve(2048);

    TableNameGroupPOD grp{};
    for (uint32_t g = 0u; g < numGroups; ++g) {
        if (!readTableNameGroupSEH(groups, g, &grp)) break;
        for (uint32_t k = 0u; k < grp.count; ++k) {
            const uint64_t key = makePairKey(grp.entries[k].tableNameHash, grp.entries[k].assetHash);
            if (seenTables.insert(key).second) {
                queue_.push_back(TableDesc{grp.entries[k].tableNameHash, grp.entries[k].assetHash});
            }
        }
    }

    if (queue_.empty()) {
        // Fallback: if g_TableNameMap is empty but g_TextMetaDataStore already has resident slots,
        // wait only if neither source has entries yet (never latch metaStoreScanned_ on empty early-boot probe!).
        if (!enqueueExtraMetaStoreSlots(false)) return false;
    } else {
        std::sort(queue_.begin(), queue_.end(), [](const TableDesc& a, const TableDesc& b) {
            if (a.tableNameHash != b.tableNameHash) return a.tableNameHash < b.tableNameHash;
            return a.assetHash < b.assetHash;
        });
    }

    outFile_.open(tmpPath_, std::ios::binary | std::ios::trunc);
    if (!outFile_) {
        if (logFn_) logFn_("[FullGameDump] ERROR: failed to open temp output file");
        state_.store(State::Failed, std::memory_order_release);
        return false;
    }
    writeBuf_.reserve(65536u);
    uniqueLabels_.reserve(65536u);
    dumpedSlots_.reserve(2048u);
    stats_.tablesFound = queue_.size();
    cursor_ = 0u;
    waveCount_ = 0u;

    if (logFn_) {
        logFn_("[FullGameDump] Starting enumeration on TID=%lu (%zu initial tables, numGroups=%u, baseIndex=%u, poolCap=%u, metaStore=%d)",
               static_cast<unsigned long>(GetCurrentThreadId()),
               queue_.size(), numGroups, baseIndex_, poolCap_,
               rt_.textMetaDataStorePtr ? 1 : 0);
    }
    return true;
}

bool FullGameTableDumper::enqueueExtraMetaStoreSlots(bool latchOnEmpty) {
    if (metaStoreScanned_ || !rt_.textMetaDataStorePtr) return false;

    StoreHeaderPOD hdr{};
    if (!readStoreHeaderSEH(rt_.textMetaDataStorePtr, rt_.textMetaDataStoreVtable, &hdr)) {
        return false;
    }

    size_t added = 0u;
    for (uint32_t slotIdx = 0u; slotIdx < hdr.poolCapacity; ++slotIdx) {
        if (dumpedSlots_.find(slotIdx) != dumpedSlots_.end()) continue;
        SlotMapPOD sm{};
        if (!readSlotMapSEH(&hdr, slotIdx, &sm)) continue;
        TableDesc desc{};
        desc.tableNameHash = sm.fileNameHash;
        desc.assetHash     = sm.fileNameHash;
        desc.directSlotIdx = slotIdx;
        desc.retryCount    = 0u;
        desc.fromMetaStore = true;
        queue_.push_back(desc);
        ++added;
    }

    if (added > 0u || latchOnEmpty) {
        metaStoreScanned_ = true;
    }

    if (added > 0u) {
        stats_.metaStoreTablesAdded += added;
        stats_.tablesFound += added;
        if (logFn_) {
            logFn_("[FullGameDump] Queued %zu additional resident g_TextMetaDataStore slot(s) not covered by g_TableNameMap",
                   added);
        }
        return true;
    }
    return false;
}

void FullGameTableDumper::startNextWave(uint64_t nowMs) {
    for (WaveSlot& ws : wave_) {
        ws = WaveSlot{};
    }

    constexpr size_t kMaxResidentPerTick = 4u;
    size_t pendingStreamCount = 0u;
    size_t wavePlaced         = 0u;
    size_t residentDumped     = 0u;

    while (cursor_ < queue_.size() && wavePlaced < kWaveSize && residentDumped < kMaxResidentPerTick) {
        const TableDesc desc = queue_[cursor_++];
        if (desc.fromMetaStore) {
            if (dumpedSlots_.find(desc.directSlotIdx) != dumpedSlots_.end()) continue;
            StoreHeaderPOD hdr{};
            SlotMapPOD sm{};
            if (readStoreHeaderSEH(rt_.textMetaDataStorePtr, rt_.textMetaDataStoreVtable, &hdr) &&
                readSlotMapSEH(&hdr, desc.directSlotIdx, &sm)) {
                const size_t rows = dumpSwissGroupsToStream(desc.tableNameHash, desc.assetHash, sm.numGroups, sm.groups);
                stats_.totalRows += rows;
                ++stats_.tablesDumped;
                dumpedSlots_.insert(desc.directSlotIdx);
                ++residentDumped;
            } else {
                ++stats_.tablesSkipped;
            }
            continue;
        }

        uint32_t strIdx = kInvalidStrIndex;
        if (!callResolveStrIndexSEH(rt_.resolveStrIndex, desc.assetHash, &strIdx)) {
            ++stats_.tablesSkipped;
            continue;
        }
        const uint32_t masked = strIdx & kInvalidStrIndex;
        if (masked == kInvalidStrIndex || masked < baseIndex_) {
            ++stats_.tablesSkipped;
            continue;
        }
        const uint32_t slotIdx = masked - baseIndex_;
        if (slotIdx >= poolCap_ || slotIdx >= kMaxPoolCapacity) {
            ++stats_.tablesSkipped;
            continue;
        }

        // If the table is ALREADY resident in g_TextMetaDataStore (e.g. global/HUD), dump immediately
        // without issuing strRequest::Request/Release so we never perturb active game refcounts!
        // Capped at kMaxResidentPerTick (4) per tick to prevent single-frame hitches on large tables.
        if (const void* alreadyMap = callGetSlotObjectSEH(rt_.getSlotObject, slotIdx)) {
            const size_t rows = dumpTextMapToStream(desc.tableNameHash, desc.assetHash, alreadyMap);
            stats_.totalRows += rows;
            ++stats_.tablesDumped;
            dumpedSlots_.insert(slotIdx);
            ++residentDumped;
            continue;
        }

        WaveSlot& ws = wave_[wavePlaced++];
        ws.desc     = desc;
        ws.req      = kInvalidStrIndex;
        ws.strIndex = masked;
        ws.slotIdx  = slotIdx;
        ws.active   = true;
        if (callStrRequestSEH(rt_.request, &ws.req, masked)) {
            ws.requested = true;
            ++pendingStreamCount;
        } else {
            ws.active = false;
            ++stats_.tablesSkipped;
        }
    }

    ++waveCount_;
    waveTicks_   = 0u;
    waveStartMs_ = nowMs;

    if ((waveCount_ % 10u) == 0u && logFn_) {
        logFn_("[FullGameDump] progress: %zu/%zu queue (dumped=%zu, retried=%zu, skipped=%zu, rows=%zu, unique=%zu)",
               cursor_, queue_.size(), stats_.tablesDumped, stats_.tablesRetried, stats_.tablesSkipped,
               stats_.totalRows, uniqueLabels_.size());
    }

    if (pendingStreamCount == 0u && cursor_ >= queue_.size()) {
        if (!enqueueExtraMetaStoreSlots()) {
            finishAndCommit(nowMs);
        }
    }
}

void FullGameTableDumper::pollCurrentWave(uint64_t nowMs) {
    ++waveTicks_;
    size_t stillPending = 0u;

    for (WaveSlot& ws : wave_) {
        if (!ws.active || !ws.requested || ws.dumped) continue;
        bool loaded = false;
        if (callStrHasLoadedSEH(rt_.hasLoaded, &ws.req, &loaded) && loaded) {
            const void* pTextMap = callGetSlotObjectSEH(rt_.getSlotObject, ws.slotIdx);
            if (pTextMap) {
                const size_t rows = dumpTextMapToStream(ws.desc.tableNameHash, ws.desc.assetHash, pTextMap);
                stats_.totalRows += rows;
                ++stats_.tablesDumped;
                dumpedSlots_.insert(ws.slotIdx);
            } else {
                ++stats_.tablesSkipped;
            }
            callStrReleaseSEH(rt_.release, &ws.req);
            ws.requested = false;
            ws.dumped    = true;
            ws.active    = false;
        } else {
            ++stillPending;
        }
    }

    if (stillPending > 0u) {
        const bool timedOut = (waveTicks_ >= kWaveTimeoutTicks) || (nowMs - waveStartMs_ >= kWaveTimeoutMs);
        if (!timedOut) return;

        // Timeout reached: release EVERY pending handle unconditionally so nothing ever leaks or stalls,
        // then re-queue timed-out entries (up to maxRetries_) instead of silently dropping them!
        size_t requeued  = 0u;
        size_t exhausted = 0u;
        for (WaveSlot& ws : wave_) {
            if (ws.requested) {
                callStrReleaseSEH(rt_.release, &ws.req);
                ws.requested = false;
                ws.active    = false;
                if (ws.desc.retryCount < maxRetries_) {
                    TableDesc retryDesc = ws.desc;
                    ++retryDesc.retryCount;
                    queue_.push_back(retryDesc);
                    ++stats_.tablesRetried;
                    ++requeued;
                } else {
                    ++stats_.tablesSkipped;
                    ++exhausted;
                }
            }
        }
        if (logFn_ && (requeued > 0u || exhausted > 0u)) {
            logFn_("[FullGameDump] Wave %zu timed out: released %zu pending (%zu re-queued for retry, %zu exhausted/skipped)",
                   waveCount_, requeued + exhausted, requeued, exhausted);
        }
    }

    if (cursor_ >= queue_.size()) {
        if (enqueueExtraMetaStoreSlots()) {
            startNextWave(nowMs);
        } else {
            finishAndCommit(nowMs);
        }
    } else {
        startNextWave(nowMs);
    }
}

void FullGameTableDumper::finishAndCommit(uint64_t nowMs) {
    flushWriteBuf();
    bool ok = false;
    if (outFile_.is_open()) {
        outFile_.flush();
        const bool good = outFile_.good();
        outFile_.close();
        if (good && !outFile_.fail()) {
            ok = (MoveFileExW(tmpPath_.c_str(), outPath_.c_str(),
                              MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) != FALSE);
        }
        if (!ok) DeleteFileW(tmpPath_.c_str());
    }

    stats_.uniqueHashes = uniqueLabels_.size();
    stats_.elapsedMs    = (nowMs >= startEnumMs_) ? (nowMs - startEnumMs_) : 0ull;
    stats_.finished     = true;
    stats_.ok           = ok;
    state_.store(ok ? State::Done : State::Failed, std::memory_order_release);

    if (logFn_) {
        logFn_("[FullGameDump] DONE: ok=%d tables_found=%zu (meta_added=%zu) tables_dumped=%zu tables_retried=%zu tables_skipped=%zu total_rows=%zu unique_hashes=%zu elapsed_ms=%llu",
               ok ? 1 : 0, stats_.tablesFound, stats_.metaStoreTablesAdded, stats_.tablesDumped,
               stats_.tablesRetried, stats_.tablesSkipped,
               stats_.totalRows, stats_.uniqueHashes, static_cast<unsigned long long>(stats_.elapsedMs));
    }

    // Release temporary tracking memory once finished.
    queue_.clear();
    queue_.shrink_to_fit();
    uniqueLabels_.clear();
    dumpedSlots_.clear();
    writeBuf_.clear();
    writeBuf_.shrink_to_fit();
}

void FullGameTableDumper::tick(uint64_t nowMs) {
    const State st = state_.load(std::memory_order_acquire);
    if (st != State::WaitingBoot && st != State::StreamingWave) return;
    if (minTickIntervalMs_ > 0ull && lastTickMs_ != 0ull && (nowMs - lastTickMs_) < minTickIntervalMs_) {
        return;
    }
    lastTickMs_ = nowMs;

    try {
        if (st == State::WaitingBoot) {
            if (!isBootDelayElapsed(nowMs)) return;
            if (!beginEnumeration(nowMs)) return;
            state_.store(State::StreamingWave, std::memory_order_release);
            startNextWave(nowMs);
            return;
        }
        if (st == State::StreamingWave) {
            pollCurrentWave(nowMs);
        }
    } catch (...) {
        abortAndReleaseAll();
        stats_.finished = true;
        stats_.ok       = false;
        state_.store(State::Failed, std::memory_order_release);
    }
}

}  // namespace av::dumper
