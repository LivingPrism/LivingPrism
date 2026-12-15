// ArabicVice - Pre-Boot PE Locator, Fail-Closed PIC Trampolines & GTA VI 1.0.2.1 Detours
#include "hooks.h"

#include <tlhelp32.h>
#include <intrin.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <string>
#include <unordered_set>

#include "text_dumper.h"
#include "version.h"

namespace av::hooks {

// ---- Binary-Verified GTA VI 1.0.2.1 PIC Prologues ---------------------------------------------
// Verified directly against game_scarlett_master.exe (SizeOfImage=0x0B06D000, TS=0x6AF783D4).
const uint8_t kPrologueFindEntry[16] = {
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x78
};
// Binary-verified @ game_scarlett_master.exe + 0x009B30D0 (unique 20B match across 120 MB PE):
//   push r15; push r14; push rsi; push rdi; push rbx; sub rsp, 0x40;
//   mov r15, [rcx]; mov rsi, rdx; mov rdi, rcx
const uint8_t kPrologueTableHandleAssign[20] = {
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48,
    0x83, 0xEC, 0x40, 0x4C, 0x8B, 0x39, 0x48, 0x89,
    0xD6, 0x48, 0x89, 0xCF
};
// Binary-verified @ game_scarlett_master.exe + 0x009B31B0:
//   push rsi; sub rsp, 0x20; mov rsi, rcx; mov ecx, [rcx]; mov edx, [rsi+4]; call +0x04A36CDE (IsValidHandle)
const uint8_t kPrologueTableHandleRelease[18] = {
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE,
    0x8B, 0x09, 0x8B, 0x56, 0x04, 0xE8, 0xDE, 0x6C,
    0xA3, 0x04
};
// Binary-verified @ game_scarlett_master.exe + 0x037582F0:
//   push rsi; push rdi; push rbx; sub rsp, 0x30;
//   mov r10d, dword ptr [rip+0x073EC1EA] (-> game+0x0AB444E8); mov dword ptr [rcx], edx
const uint8_t kPrologueResolveSubstitution[16] = {
    0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x44,
    0x8B, 0x15, 0xEA, 0xC1, 0x3E, 0x07, 0x89, 0x11
};
const uint8_t kPrologueSubtitleCtor[15] = {
    0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x89,
    0xD7, 0x48, 0x89, 0xCB, 0x4C, 0x89, 0xC9
};
const uint8_t kPrologueScaleformLoadFont[18] = {
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
    0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xD0, 0x01,
    0x00, 0x00
};
const uint8_t kPrologueFontLibFindFont[16] = {
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x48
};

namespace {

// ---- Global Hook Runtime State ----------------------------------------------------------------
uint8_t*                 g_gameBase         = nullptr;
const TextPack*          g_pack             = nullptr;
AsyncHarvester*          g_harvester        = nullptr;
sf::ArabicFontBankCache* g_fontBankCache    = nullptr;
sf::SfFontRuntimeFns     g_sfRt{};
ResolveSubstitutionFn    g_resolveSub         = nullptr;
const uint32_t*          g_subCondMaskPtr     = nullptr;
TableHandleAssignFn      g_tableHandleAssign  = nullptr;
TableHandleReleaseFn     g_tableHandleRelease = nullptr;
LogFn                    g_log              = nullptr;
std::atomic<bool>        g_hooksEnabled{false};
std::atomic<bool>        g_installLocked{false};
std::atomic<int64_t>     g_inHook{0};
bool                     g_translateMenus     = false;
bool                     g_translateSubs      = false;
bool                     g_dumpUntranslated   = false;
bool                     g_dumpAllTables      = false;
bool                     g_dumpAllGameTables  = false;
bool                     g_injectFonts        = false;
bool                     g_probeFonts         = false;
std::atomic<uint32_t>    g_wrappedFontCount{0};

// Opt-in 3-pass SwissTable snapshot scheduler (zero hot-path cost when g_dumpAllTables == false).
std::wstring             g_dumpAllPath;
std::atomic<uint64_t>    g_findEntryCalls{0};
std::atomic<uint32_t>    g_dumpPassDone{0};
std::atomic<uint64_t>    g_dumpPass1TickMs{0};
std::atomic_flag         g_dumpInProgress = ATOMIC_FLAG_INIT;

// Opt-in full-game streaming table dumper (zero hot-path cost when g_dumpAllGameTables == false).
dumper::FullGameTableDumper g_fullDumper;
std::atomic_flag            g_fullDumpBusy = ATOMIC_FLAG_INIT;
std::atomic<uint32_t>       g_fullDumpThreadId{0u};

// Lock-free 64-slot ring buffer for formatted Arabic subtitles passed to CSubtitleItem::ctor.
// CSubtitleItem::ctor copies utf8Text into the game's heap before returning (call 0x144fb5bf0).
constexpr size_t kSubRingSlots = 64;
alignas(64) char g_subRing[kSubRingSlots][kSubRingCap]{};
std::atomic<uint32_t> g_subRingCursor{0};

// Phase-0 FontLib probe deduplication (only touched when ProbeFonts = 1).
std::mutex                      g_probeMtx;
std::unordered_set<std::string> g_probedFonts;
std::atomic<uint32_t>           g_loadFontLogged{0};

struct InHookGuard {
    InHookGuard() noexcept  { g_inHook.fetch_add(1, std::memory_order_acq_rel); }
    ~InHookGuard() noexcept { g_inHook.fetch_sub(1, std::memory_order_release); }
};

void emitLog(const char* fmt, ...) {
    if (!g_log) return;
    char buf[1024];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    g_log("%s", buf);
}

// ---- Fail-Closed, Thread-Freeze-Safe 14-Byte x64 PIC Trampoline Engine ------------------------
constexpr size_t kMaxPrologue = 24;
constexpr size_t kTrampSlotBytes = 64;
constexpr size_t kTrampSlabBytes = 4096;

uint8_t* g_trampSlab = nullptr;
size_t   g_trampUsed = 0;

struct InlineHook {
    const char* name        = "";
    uint8_t*    target      = nullptr;
    uint8_t*    trampoline  = nullptr;
    uint8_t     origBytes[kMaxPrologue]{};
    size_t      prologueLen = 0;
    bool        installed   = false;
};

InlineHook g_hkFindEntry{};
InlineHook g_hkSubCtor{};
InlineHook g_hkLoadFont{};
InlineHook g_hkFindFont{};

bool patchBytesWithThreadFreeze(uint8_t* target, const uint8_t* patch, size_t len) noexcept {
    if (!target || !patch || len == 0 || len > kMaxPrologue) return false;
    const DWORD selfPid = GetCurrentProcessId();
    const DWORD selfTid = GetCurrentThreadId();
    const uintptr_t rangeLo = reinterpret_cast<uintptr_t>(target);
    const uintptr_t rangeHi = rangeLo + len;

    for (int attempt = 0; attempt < 3; ++attempt) {
        // Stack-only handle array: zero heap allocations while peer threads are suspended!
        HANDLE suspended[1024]{};
        size_t suspendedCount = 0;
        bool overlap = true;  // Fail-closed until Thread32First succeeds and every peer RIP is verified!

        HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if (snap == INVALID_HANDLE_VALUE) return false;

        THREADENTRY32 te{};
        te.dwSize = sizeof(te);
        if (Thread32First(snap, &te)) {
            overlap = false;
            for (bool has = true; has; te.dwSize = sizeof(te), has = (Thread32Next(snap, &te) != FALSE)) {
                if (te.th32OwnerProcessID == selfPid && te.th32ThreadID != selfTid) {
                    HANDLE th = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, FALSE, te.th32ThreadID);
                    if (!th) continue;
                    if (suspendedCount >= 1024) {
                        CloseHandle(th);
                        overlap = true;
                        break;
                    }
                    if (SuspendThread(th) == static_cast<DWORD>(-1)) {
                        CloseHandle(th);
                        continue;
                    }
                    suspended[suspendedCount++] = th;

                    CONTEXT ctx{};
                    ctx.ContextFlags = CONTEXT_CONTROL;
                    if (!GetThreadContext(th, &ctx)) {
                        // Fail-closed if peer thread RIP cannot be inspected!
                        overlap = true;
                        break;
                    }
                    const uintptr_t rip = static_cast<uintptr_t>(ctx.Rip);
                    if (rip >= rangeLo && rip < rangeHi) {
                        overlap = true;
                        break;
                    }
                }
            }
        }
        CloseHandle(snap);

        bool patched = false;
        if (!overlap) {
            DWORD oldProt = 0;
            if (VirtualProtect(target, len, PAGE_EXECUTE_READWRITE, &oldProt)) {
                std::memcpy(target, patch, len);
                DWORD unused = 0;
                VirtualProtect(target, len, oldProt, &unused);
                FlushInstructionCache(GetCurrentProcess(), target, len);
                patched = true;
            }
        }

        for (size_t i = 0; i < suspendedCount; ++i) {
            ResumeThread(suspended[i]);
            CloseHandle(suspended[i]);
        }
        if (patched) return true;
        if (!overlap) return false;
        Sleep(1);
    }
    return false;
}

bool prepareTrampolineSlab() noexcept {
    if (g_trampSlab) return true;
    g_trampSlab = static_cast<uint8_t*>(
        VirtualAlloc(nullptr, kTrampSlabBytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE));
    g_trampUsed = 0;
    return g_trampSlab != nullptr;
}

void sealTrampolineSlabRX() noexcept {
    if (!g_trampSlab) return;
    DWORD oldProt = 0;
    VirtualProtect(g_trampSlab, kTrampSlabBytes, PAGE_EXECUTE_READ, &oldProt);
    FlushInstructionCache(GetCurrentProcess(), g_trampSlab, kTrampSlabBytes);
}

// Emits a 14-byte absolute indirect jump `FF 25 00 00 00 00 <addr64>` + NOP padding.
void writeAbsJump(uint8_t* dst, size_t totalLen, uint64_t targetAddr) noexcept {
    dst[0] = 0xFF;
    dst[1] = 0x25;
    dst[2] = 0x00;
    dst[3] = 0x00;
    dst[4] = 0x00;
    dst[5] = 0x00;
    std::memcpy(dst + 6, &targetAddr, sizeof(targetAddr));
    for (size_t i = 14; i < totalLen; ++i) dst[i] = 0x90;
}

bool stageTrampoline(InlineHook& hk, const char* name, uint8_t* target,
                     const uint8_t* expected, size_t prologueLen, uint8_t*& outPatchBuf) noexcept {
    hk = InlineHook{};
    hk.name = name;
    hk.target = target;
    hk.prologueLen = prologueLen;
    if (!target || !expected || prologueLen < 14 || prologueLen > kMaxPrologue) return false;
    if (!readablePtr(target, prologueLen)) {
        emitLog("[%s] FAIL: target %p not readable", name, target);
        return false;
    }

    if (std::memcmp(target, expected, prologueLen) != 0) {
        if (target[0] == 0xFF || target[0] == 0xE9) {
            emitLog("[%s] SKIP: target already hooked by another module (first byte 0x%02X)", name, target[0]);
        } else {
            emitLog("[%s] FAIL: prologue mismatch (got %02X %02X %02X %02X, expected %02X %02X %02X %02X)",
                    name, target[0], target[1], target[2], target[3],
                    expected[0], expected[1], expected[2], expected[3]);
        }
        return false;
    }

    if (!prepareTrampolineSlab() || g_trampUsed + kTrampSlotBytes > kTrampSlabBytes) return false;
    uint8_t* tramp = g_trampSlab + g_trampUsed;
    g_trampUsed += kTrampSlotBytes;

    std::memcpy(hk.origBytes, target, prologueLen);
    std::memcpy(tramp, expected, prologueLen);
    const uint64_t resumeAddr = reinterpret_cast<uint64_t>(target + prologueLen);
    writeAbsJump(tramp + prologueLen, 14, resumeAddr);

    hk.trampoline = tramp;
    outPatchBuf = tramp;
    return true;
}

// ---- SEH Leaf Helpers (zero C++ locals with destructors inside __try) -------------------------
using FindEntryFn = void* (__fastcall*)(uint64_t* tableHandleInOut, uint32_t labelHash,
                                        uint8_t exactHash, uint64_t* tableFoundOut);
using SubCtorFn   = void* (__fastcall*)(void* item, uint32_t subId, uint32_t durationMs, const char* utf8Text);
using LoadFontFn  = void  (__fastcall*)(void* store, void* a2, void* a3, void* a4);
// Binary-verified @ 0x018A1310: reads stack args 5/6/7 at [rsp+0xb0]/[rsp+0xb8]/[rsp+0xc0] and invokes arg 7!
using FindFontFn  = uint8_t (__fastcall*)(void* fontLib, void* fontResult, const char* fontName,
                                          uint32_t fontFlags, void* a5, void* a6, void* a7);
using GetRecordFn = uint8_t (__fastcall*)(void* entry, uint32_t idx, uint8_t* recordOut);

__declspec(noinline)
uint32_t resolveSubstitutionHashSEH(ResolveSubstitutionFn fn,
                                    uint32_t labelHash,
                                    const uint32_t* condMaskPtr) noexcept {
    if (!fn || !condMaskPtr) return labelHash;
    uint32_t resolved = labelHash;
    __try {
        const uint32_t condMask = *condMaskPtr;
        fn(&resolved, labelHash, &condMask);
        return (resolved != 0u) ? resolved : labelHash;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return labelHash;
    }
}

__declspec(noinline)
bool readTableHandleSEH(const uint64_t* ptr, uint64_t& outHandle) noexcept {
    outHandle = 0ull;
    if (!ptr || reinterpret_cast<uintptr_t>(ptr) < 0x10000u) return false;
    __try {
        outHandle = *ptr;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        outHandle = 0ull;
        return false;
    }
}

__declspec(noinline)
bool callTableHandleAssignSEH(TableHandleAssignFn assignFn,
                              uint64_t* handlePtr,
                              uint64_t newHandle) noexcept {
    if (!assignFn || !handlePtr) return false;
    __try {
        (void)assignFn(handlePtr, newHandle, 0u);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

__declspec(noinline)
void updateTableHandleInOutSEH(uint64_t* tableHandleInOut, uint64_t fallbackHandle) noexcept {
    if (!tableHandleInOut || reinterpret_cast<uintptr_t>(tableHandleInOut) < 0x10000u) return;
    __try {
        if (!isValidTextTableHandle(*tableHandleInOut)) {
            *tableHandleInOut = fallbackHandle;
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
    }
}

__declspec(noinline)
void updateTableFoundOutSEH(uint64_t* tableFoundOut,
                            uint64_t specificInHandle,
                            TableHandleAssignFn assignFn) noexcept {
    if (!tableFoundOut || reinterpret_cast<uintptr_t>(tableFoundOut) < 0x10000u) return;
    __try {
        const uint64_t prev = *tableFoundOut;
        const bool prevSpecific = isSpecificTextTableHandle(prev);
        const bool inSpecific   = isSpecificTextTableHandle(specificInHandle);

        if (inSpecific) {
            if (prevSpecific && prev == specificInHandle) {
                // Already owns a ref on the exact specific table handle: preserve with zero refcount churn.
                return;
            }
            if (assignFn && callTableHandleAssignSEH(assignFn, tableFoundOut, specificInHandle)) {
                if (isValidTextTableHandle(*tableFoundOut)) {
                    return;
                }
            }
            // Assign unavailable or faulted: preserve an intact specific handle if present, else safe fallback.
            if (isSpecificTextTableHandle(*tableFoundOut)) {
                return;
            }
            *tableFoundOut = kAnyTextTableId;
            return;
        }

        if (prevSpecific) {
            // Preserve the caller's already-loaded specific table handle (net refcount delta = 0;
            // never downgrade to kAnyTextTableId which breaks IsTableLoaded during background streaming!).
            return;
        }

        *tableFoundOut = kAnyTextTableId;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
    }
}

__declspec(noinline)
bool copyCStringSEH(const char* src, char* dst, size_t cap) noexcept {
    if (!dst || cap == 0) return false;
    dst[0] = '\0';
    if (!src || reinterpret_cast<uintptr_t>(src) < 0x10000u) return false;
    __try {
        size_t n = 0;
        while (n + 1 < cap) {
            const char c = src[n];
            dst[n] = c;
            if (c == '\0') return n > 0;
            ++n;
        }
        dst[cap - 1] = '\0';
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        dst[0] = '\0';
        return false;
    }
}

__declspec(noinline)
bool extractOriginalEntryTextSEH(void* entry, char* outBuf, size_t outCap) noexcept {
    if (!entry || !outBuf || outCap == 0) return false;
    outBuf[0] = '\0';
    __try {
        auto* const* vtbl = *reinterpret_cast<void* const* const*>(entry);
        if (!vtbl || reinterpret_cast<uintptr_t>(vtbl) < 0x10000u) return false;
        auto fn = reinterpret_cast<GetRecordFn>(vtbl[1]);
        if (!fn || reinterpret_cast<uintptr_t>(fn) < 0x10000u) return false;
        alignas(16) uint8_t record[64]{};
        if (fn(entry, 0u, record) == 0u) return false;
        const char* str = *reinterpret_cast<const char* const*>(record + 0x18);
        if (!str || reinterpret_cast<uintptr_t>(str) < 0x10000u) return false;
        size_t n = 0;
        while (n + 1 < outCap) {
            const char c = str[n];
            outBuf[n] = c;
            if (c == '\0') return n > 0;
            ++n;
        }
        outBuf[outCap - 1] = '\0';
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        outBuf[0] = '\0';
        return false;
    }
}

struct FontProbeSnapshot {
    uint64_t fontLibVtblRva     = 0;
    uint64_t movieDefPtr        = 0;
    uint64_t movieDefVtblRva    = 0;
    uint64_t fontResPtr         = 0;
    uint64_t fontResVtblRva     = 0;
    uint64_t fontResSlots[16]{};
    uint64_t fontResWords[8]{};
    uint32_t innerFontFieldOff  = 0;
    uint64_t innerFontVtblRva   = 0;
    uint64_t innerFontSlots[16]{};
    bool     hasInnerFont       = false;
};

__declspec(noinline)
void* readFontResultResourceSEH(const void* fontResult) noexcept {
    if (!fontResult || reinterpret_cast<uintptr_t>(fontResult) < 0x10000u) return nullptr;
    __try {
        return *reinterpret_cast<void* const*>(static_cast<const uint8_t*>(fontResult) + 8);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return nullptr;
    }
}

__declspec(noinline)
bool captureFontProbeSEH(const uint8_t* gameBase, void* fontLib, void* fontResult,
                         FontProbeSnapshot* out) noexcept {
    if (!gameBase || !out) return false;
    const uint64_t baseAddr = reinterpret_cast<uint64_t>(gameBase);
    const uint64_t endAddr  = (baseAddr <= UINT64_MAX - kExpectedImageSize)
                                  ? (baseAddr + kExpectedImageSize)
                                  : UINT64_MAX;

    auto toRva = [baseAddr, endAddr](uint64_t p) noexcept -> uint64_t {
        return (p >= baseAddr && p < endAddr) ? (p - baseAddr) : 0u;
    };

    __try {
        if (fontLib && reinterpret_cast<uintptr_t>(fontLib) >= 0x10000u) {
            const uint64_t vt = *reinterpret_cast<const uint64_t*>(fontLib);
            out->fontLibVtblRva = toRva(vt);
        }
        if (!fontResult || reinterpret_cast<uintptr_t>(fontResult) < 0x10000u) return true;

        const uint64_t mdef = *reinterpret_cast<const uint64_t*>(fontResult);
        const uint64_t fres = *reinterpret_cast<const uint64_t*>(static_cast<const uint8_t*>(fontResult) + 8);
        out->movieDefPtr = mdef;
        out->fontResPtr  = fres;

        if (mdef >= 0x10000u) {
            out->movieDefVtblRva = toRva(*reinterpret_cast<const uint64_t*>(mdef));
        }
        if (fres >= 0x10000u) {
            const uint64_t vt = *reinterpret_cast<const uint64_t*>(fres);
            out->fontResVtblRva = toRva(vt);
            if (vt >= baseAddr && vt < endAddr && (endAddr - vt) >= 16u * 8u) {
                const auto* slots = reinterpret_cast<const uint64_t*>(vt);
                for (int i = 0; i < 16; ++i) out->fontResSlots[i] = toRva(slots[i]);
            }
            const auto* words = reinterpret_cast<const uint64_t*>(fres);
            for (int i = 0; i < 8; ++i) {
                out->fontResWords[i] = words[i];
                // Inspect member pointers at +0x10..+0x38 for nested Render::Font / FontData vtable.
                if (i >= 2 && !out->hasInnerFont && words[i] >= 0x10000u && (words[i] & 7u) == 0u) {
                    const uint64_t candVt = *reinterpret_cast<const uint64_t*>(words[i]);
                    const uint64_t candRva = toRva(candVt);
                    if (candRva != 0u && candVt < endAddr && (endAddr - candVt) >= 16u * 8u) {
                        out->hasInnerFont = true;
                        out->innerFontFieldOff = static_cast<uint32_t>(i * 8);
                        out->innerFontVtblRva = candRva;
                        const auto* islots = reinterpret_cast<const uint64_t*>(candVt);
                        for (int k = 0; k < 16; ++k) out->innerFontSlots[k] = toRva(islots[k]);
                    }
                }
            }
        }
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

void maybeTriggerTableDump() noexcept {
    const uint32_t done = g_dumpPassDone.load(std::memory_order_acquire);
    if (done >= 3u) return;

    if (done == 0u) {
        const uint64_t calls = g_findEntryCalls.fetch_add(1u, std::memory_order_relaxed) + 1u;
        if (calls < 50u) return;
    } else {
        const uint64_t elapsed = GetTickCount64() - g_dumpPass1TickMs.load(std::memory_order_acquire);
        if (done == 1u && elapsed < 15000ull) return;
        if (done == 2u && elapsed < 30000ull) return;
    }

    if (g_dumpInProgress.test_and_set(std::memory_order_acquire)) return;
    struct FlagGuard {
        std::atomic_flag& f;
        ~FlagGuard() noexcept { f.clear(std::memory_order_release); }
    } flagGuard{g_dumpInProgress};

    const uint32_t curDone = g_dumpPassDone.load(std::memory_order_acquire);
    if (curDone >= 3u) return;
    const uint32_t passNum = curDone + 1u;
    if (passNum == 2u && (GetTickCount64() - g_dumpPass1TickMs.load(std::memory_order_acquire)) < 15000ull) return;
    if (passNum == 3u && (GetTickCount64() - g_dumpPass1TickMs.load(std::memory_order_acquire)) < 30000ull) return;

    (void)dumper::dumpAllLoadedTextTables(g_gameBase, g_dumpAllPath, g_log, passNum);
    if (passNum == 1u) {
        g_dumpPass1TickMs.store(GetTickCount64(), std::memory_order_release);
    }
    g_dumpPassDone.store(passNum, std::memory_order_release);
}

void maybeTickFullGameDumper() noexcept {
    const auto st = g_fullDumper.state();
    if (st == dumper::FullGameTableDumper::State::Idle ||
        st == dumper::FullGameTableDumper::State::Failed) {
        return;
    }

    // Wait until post-boot delay has elapsed BEFORE CAS-latching g_fullDumpThreadId so early
    // init/Scaleform threads (t < minBootDelayMs) never steal ownership before 3D gameplay starts!
    const uint64_t nowMs = GetTickCount64();
    if (st == dumper::FullGameTableDumper::State::Done && !g_fullDumper.shouldPollDelta(nowMs)) {
        return;
    }
    if (!g_fullDumper.tryClaimThread(nowMs, static_cast<uint32_t>(GetCurrentThreadId()), g_fullDumpThreadId)) {
        return;
    }

    if (g_fullDumpBusy.test_and_set(std::memory_order_acquire)) return;
    struct FlagGuard {
        std::atomic_flag& f;
        ~FlagGuard() noexcept { f.clear(std::memory_order_release); }
    } guard{g_fullDumpBusy};
    const auto curSt = g_fullDumper.state();
    if (curSt == dumper::FullGameTableDumper::State::Idle ||
        curSt == dumper::FullGameTableDumper::State::Failed) {
        return;
    }
    g_fullDumper.tick(nowMs);
}

// ---- Hook 1: CTextDatabase::FindEntry @ 0x037580D0 --------------------------------------------
void* __fastcall hkFindEntry(uint64_t* tableHandleInOut, uint32_t labelHash,
                             uint8_t exactHash, uint64_t* tableFoundOut) {
    InHookGuard guard;
    const bool enabled = g_hooksEnabled.load(std::memory_order_acquire);
    if (g_dumpAllTables && enabled) {
        maybeTriggerTableDump();
    }
    if (g_dumpAllGameTables && enabled) {
        maybeTickFullGameDumper();
    }
    uint32_t resolvedHash = labelHash;
    if (enabled && g_translateMenus && g_pack) {
        const SyntheticTextEntry* hit = lookupLabelWithSubstitution(
            *g_pack, labelHash, exactHash, g_resolveSub, g_subCondMaskPtr, &resolvedHash);
        if (hit) {
            applyFindEntryHitHandles(tableHandleInOut, tableFoundOut,
                                     g_tableHandleRelease, g_tableHandleAssign);
            return const_cast<SyntheticTextEntry*>(hit);
        }
    }

    auto orig = reinterpret_cast<FindEntryFn>(g_hkFindEntry.trampoline);
    void* res = orig(tableHandleInOut, labelHash, exactHash, tableFoundOut);

    if (res && g_dumpUntranslated && g_harvester && enabled) {
        if (!g_translateMenus && exactHash == 0u && g_resolveSub && g_subCondMaskPtr) {
            resolvedHash = resolveSubstitutionHashSEH(g_resolveSub, labelHash, g_subCondMaskPtr);
        }
        char english[4096];
        if (extractOriginalEntryTextSEH(res, english, sizeof(english))) {
            g_harvester->tryPush(AsyncHarvester::Kind::Label, resolvedHash, english);
        }
    }
    return res;
}

// ---- Hook 2: CSubtitleItem::ctor @ 0x027F72B0 (opt-in via TranslateSubtitles=1) ---------------
void* __fastcall hkSubtitleCtor(void* item, uint32_t subId, uint32_t durationMs, const char* utf8Text) {
    InHookGuard guard;
    auto orig = reinterpret_cast<SubCtorFn>(g_hkSubCtor.trampoline);
    if (!g_hooksEnabled.load(std::memory_order_acquire) || !utf8Text) {
        return orig(item, subId, durationMs, utf8Text);
    }

    char raw[kSubRingCap];
    if (copyCStringSEH(utf8Text, raw, sizeof(raw))) {
        if (g_translateSubs && g_pack) {
            const uint32_t slot = g_subRingCursor.fetch_add(1u, std::memory_order_relaxed) & (kSubRingSlots - 1u);
            if (g_pack->formatSubtitleMatch(raw, g_subRing[slot], kSubRingCap)) {
                return orig(item, subId, durationMs, g_subRing[slot]);
            }
            // SubtitleFormatSpeaker (@ 0x027F7A70) formats "~HC_0x...~<spk>:~s~ <body>" AFTER hkFindEntry
            // already translated speaker + body to VisualRtl Arabic; move colored speaker to visual RIGHT of line 1!
            if (g_pack->shapingMode() == shaper::ShapingMode::VisualRtl &&
                shaper::reorderAlreadyArabicSpeakerLine(raw, g_subRing[slot], kSubRingCap)) {
                return orig(item, subId, durationMs, g_subRing[slot]);
            }
        }
        if (g_dumpUntranslated && g_harvester) {
            (void)harvestUntranslatedSubtitle(*g_harvester, raw);
        }
    }
    return orig(item, subId, durationMs, utf8Text);
}

// ---- Phase-0 Read-Only Font Probe Hooks (only installed when ProbeFonts=1) --------------------
void __fastcall hkScaleformLoadFont(void* store, void* a2, void* a3, void* a4) {
    InHookGuard guard;
    if (g_hooksEnabled.load(std::memory_order_acquire) && g_probeFonts) {
        const uint32_t n = g_loadFontLogged.fetch_add(1u, std::memory_order_relaxed);
        if (n < 16u) {
            emitLog("[Probe/LoadFont #%u] ScaleformStore=%p a2=%p a3=%p a4=%p", n, store, a2, a3, a4);
        }
    }
    auto orig = reinterpret_cast<LoadFontFn>(g_hkLoadFont.trampoline);
    orig(store, a2, a3, a4);
}

uint8_t __fastcall hkFontLibFindFont(void* fontLib, void* fontResult, const char* fontName,
                                     uint32_t fontFlags, void* a5, void* a6, void* a7) {
    InHookGuard guard;
    auto orig = reinterpret_cast<FindFontFn>(g_hkFindFont.trampoline);
    const uint8_t found = orig(fontLib, fontResult, fontName, fontFlags, a5, a6, a7);

    const bool enabled = g_hooksEnabled.load(std::memory_order_acquire);

    // Phase-1 In-RAM Composite Render::Font Arabic glyph injector (idempotent, fast-path lock-free).
    if (enabled && found != 0u && g_injectFonts && g_fontBankCache && fontResult) {
        void* fontRes = readFontResultResourceSEH(fontResult);
        if (fontRes) {
            const sf::WrapResult wr = sf::wrapFontResource(fontRes, g_sfRt, *g_fontBankCache);
            if (wr.status == sf::WrapStatus::Wrapped) {
                char nameBuf[128]{};
                if (!copyCStringSEH(fontName, nameBuf, sizeof(nameBuf))) {
                    std::strcpy(nameBuf, "<unnamed>");
                }
                const uint32_t total = g_wrappedFontCount.fetch_add(1u, std::memory_order_relaxed) + 1u;
                emitLog("[FontInject] Wrapped '%s' (flags=0x%X, ascent=%.1f, scale=%.2f, glyphs=%zu, total=%u)",
                        nameBuf, fontFlags, static_cast<double>(wr.innerAscent),
                        static_cast<double>(wr.appliedScale), wr.glyphCount, total);
            }
        }
    }

    if (enabled && g_probeFonts) {
        char nameBuf[128]{};
        if (!copyCStringSEH(fontName, nameBuf, sizeof(nameBuf))) {
            std::strcpy(nameBuf, "<null>");
        }
        char keyBuf[160];
        std::snprintf(keyBuf, sizeof(keyBuf), "%s|0x%X|%u", nameBuf, fontFlags, static_cast<unsigned>(found));

        bool shouldLog = false;
        {
            std::lock_guard<std::mutex> lk(g_probeMtx);
            if (g_probedFonts.size() < 128 && g_probedFonts.insert(keyBuf).second) {
                shouldLog = true;
            }
        }
        if (shouldLog) {
            FontProbeSnapshot snap{};
            captureFontProbeSEH(g_gameBase, fontLib, found ? fontResult : nullptr, &snap);
            emitLog("[Probe/FindFont] name='%s' flags=0x%X found=%u FontLib=%p (vt=+0x%llX) MovieDef=%p (vt=+0x%llX) FontRes=%p (vt=+0x%llX)",
                    nameBuf, fontFlags, static_cast<unsigned>(found),
                    fontLib, static_cast<unsigned long long>(snap.fontLibVtblRva),
                    reinterpret_cast<void*>(snap.movieDefPtr), static_cast<unsigned long long>(snap.movieDefVtblRva),
                    reinterpret_cast<void*>(snap.fontResPtr), static_cast<unsigned long long>(snap.fontResVtblRva));
            if (found && snap.fontResVtblRva != 0u) {
                emitLog("  FontRes vtable[0..7] : +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX",
                        static_cast<unsigned long long>(snap.fontResSlots[0]),
                        static_cast<unsigned long long>(snap.fontResSlots[1]),
                        static_cast<unsigned long long>(snap.fontResSlots[2]),
                        static_cast<unsigned long long>(snap.fontResSlots[3]),
                        static_cast<unsigned long long>(snap.fontResSlots[4]),
                        static_cast<unsigned long long>(snap.fontResSlots[5]),
                        static_cast<unsigned long long>(snap.fontResSlots[6]),
                        static_cast<unsigned long long>(snap.fontResSlots[7]));
                emitLog("  FontRes vtable[8..15]: +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX",
                        static_cast<unsigned long long>(snap.fontResSlots[8]),
                        static_cast<unsigned long long>(snap.fontResSlots[9]),
                        static_cast<unsigned long long>(snap.fontResSlots[10]),
                        static_cast<unsigned long long>(snap.fontResSlots[11]),
                        static_cast<unsigned long long>(snap.fontResSlots[12]),
                        static_cast<unsigned long long>(snap.fontResSlots[13]),
                        static_cast<unsigned long long>(snap.fontResSlots[14]),
                        static_cast<unsigned long long>(snap.fontResSlots[15]));
                if (snap.hasInnerFont) {
                    emitLog("  InnerFont @ FontRes+0x%X (vt=+0x%llX):",
                            snap.innerFontFieldOff, static_cast<unsigned long long>(snap.innerFontVtblRva));
                    emitLog("    InnerFont vtable[0..7] : +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX",
                            static_cast<unsigned long long>(snap.innerFontSlots[0]),
                            static_cast<unsigned long long>(snap.innerFontSlots[1]),
                            static_cast<unsigned long long>(snap.innerFontSlots[2]),
                            static_cast<unsigned long long>(snap.innerFontSlots[3]),
                            static_cast<unsigned long long>(snap.innerFontSlots[4]),
                            static_cast<unsigned long long>(snap.innerFontSlots[5]),
                            static_cast<unsigned long long>(snap.innerFontSlots[6]),
                            static_cast<unsigned long long>(snap.innerFontSlots[7]));
                    emitLog("    InnerFont vtable[8..15]: +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX +0x%llX",
                            static_cast<unsigned long long>(snap.innerFontSlots[8]),
                            static_cast<unsigned long long>(snap.innerFontSlots[9]),
                            static_cast<unsigned long long>(snap.innerFontSlots[10]),
                            static_cast<unsigned long long>(snap.innerFontSlots[11]),
                            static_cast<unsigned long long>(snap.innerFontSlots[12]),
                            static_cast<unsigned long long>(snap.innerFontSlots[13]),
                            static_cast<unsigned long long>(snap.innerFontSlots[14]),
                            static_cast<unsigned long long>(snap.innerFontSlots[15]));
                }
            }
        }
    }
    return found;
}

__declspec(noinline)
bool matchGamePeHeadersSEH(const uint8_t* base) noexcept {
    if (!base || reinterpret_cast<uintptr_t>(base) < 0x10000u) return false;
    __try {
        const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
        if (dos->e_magic != IMAGE_DOS_SIGNATURE) return false;
        if (dos->e_lfanew <= 0 || dos->e_lfanew > 0x4000) return false;
        const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
        if (nt->Signature != IMAGE_NT_SIGNATURE) return false;
        if (nt->OptionalHeader.Magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC) return false;
        return nt->OptionalHeader.SizeOfImage == kExpectedImageSize &&
               nt->FileHeader.TimeDateStamp == kExpectedTimeStamp;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

uint8_t* walkVirtualQueryForPe(bool imageOnly) noexcept {
    uintptr_t cur = 0x10000u;
    MEMORY_BASIC_INFORMATION mi{};
    while (cur < 0x00007FFFFFFFFFFFull && VirtualQuery(reinterpret_cast<const void*>(cur), &mi, sizeof(mi))) {
        const bool typeOk = imageOnly ? (mi.Type == MEM_IMAGE) : (mi.Type != MEM_IMAGE);
        if (mi.State == MEM_COMMIT && typeOk && mi.AllocationBase == mi.BaseAddress) {
            const DWORD prot = mi.Protect & 0xFFu;
            const bool isReadable =
                (prot == PAGE_READONLY || prot == PAGE_READWRITE || prot == PAGE_WRITECOPY ||
                 prot == PAGE_EXECUTE_READ || prot == PAGE_EXECUTE_READWRITE || prot == PAGE_EXECUTE_WRITECOPY);
            if (isReadable && !(mi.Protect & (PAGE_GUARD | PAGE_NOACCESS))) {
                auto* b = static_cast<uint8_t*>(mi.BaseAddress);
                if (matchGamePe1021(b)) {
                    return b;
                }
            }
        }
        const uintptr_t next = reinterpret_cast<uintptr_t>(mi.BaseAddress) + mi.RegionSize;
        if (next <= cur) break;
        cur = next;
    }
    return nullptr;
}

inline bool isAsciiLowerEq(std::string_view sv, std::string_view lower) noexcept {
    if (sv.size() != lower.size()) return false;
    for (size_t i = 0u; i < sv.size(); ++i) {
        const char c = (sv[i] >= 'A' && sv[i] <= 'Z') ? static_cast<char>(sv[i] - 'A' + 'a') : sv[i];
        if (c != lower[i]) return false;
    }
    return true;
}

inline bool isAsciiLowerPrefix(std::string_view sv, std::string_view lowerPrefix) noexcept {
    if (sv.size() < lowerPrefix.size()) return false;
    for (size_t i = 0u; i < lowerPrefix.size(); ++i) {
        const char c = (sv[i] >= 'A' && sv[i] <= 'Z') ? static_cast<char>(sv[i] - 'A' + 'a') : sv[i];
        if (c != lowerPrefix[i]) return false;
    }
    return true;
}

}  // namespace

std::string_view stripSubtitleSpeakerPrefix(std::string_view raw) noexcept {
    if (raw.size() < 8u || raw[0] != '~') return raw;
    const size_t closeTag = raw.find('~', 1u);
    if (closeTag == std::string_view::npos || closeTag < 2u || closeTag > 48u) return raw;
    const std::string_view tagBody = raw.substr(1u, closeTag - 1u);
    for (char c : tagBody) {
        if (c == ' ' || c == '\t' || c == '\r' || c == '\n') return raw;
    }
    if (isAsciiLowerEq(tagBody, "n") || isAsciiLowerEq(tagBody, "s") ||
        isAsciiLowerEq(tagBody, "rp") || isAsciiLowerEq(tagBody, "t") || isAsciiLowerEq(tagBody, "z") ||
        isAsciiLowerPrefix(tagBody, "sl:") || isAsciiLowerPrefix(tagBody, "lr:")) {
        return raw;
    }

    const size_t spkStart  = closeTag + 1u;
    const size_t spkMaxEnd = (std::min)(raw.size(), spkStart + 132u);  // <= 128B speaker + 4B ":~s~"
    size_t colon = std::string_view::npos;
    for (size_t k = spkStart; k + 4u <= spkMaxEnd; ++k) {
        if (raw[k] == '\n' || raw[k] == '\r') return raw;
        if (raw[k] == '~' && k + 2u < raw.size() &&
            (raw[k + 1u] == 'n' || raw[k + 1u] == 'N') && raw[k + 2u] == '~') {
            return raw;
        }
        if (raw[k] == ':' && raw[k + 1u] == '~' &&
            (raw[k + 2u] == 's' || raw[k + 2u] == 'S') && raw[k + 3u] == '~') {
            colon = k;
            break;
        }
    }
    if (colon == std::string_view::npos || colon <= spkStart || (colon - spkStart) > 128u) {
        return raw;
    }

    size_t bodyStart = colon + 4u;
    if (bodyStart < raw.size() && raw[bodyStart] == ' ') ++bodyStart;
    if (bodyStart >= raw.size()) return raw;
    return raw.substr(bodyStart);
}

bool harvestUntranslatedSubtitle(AsyncHarvester& harvester, const char* rawUtf8) noexcept {
    if (!rawUtf8 || rawUtf8[0] == '\0') return false;
    const std::string_view clean = stripSubtitleSpeakerPrefix(std::string_view(rawUtf8));
    if (clean.empty() || shaper::containsArabic(clean)) return false;
    return harvester.tryPush(AsyncHarvester::Kind::Subtitle, fnv1a64(clean), clean.data());
}

// ---- Substitution-Aware O(1) Label Lookup & Handle Management (Hot Path & Unit-Testable) ------
void applyFindEntryHitHandles(uint64_t* tableHandleInOut,
                              uint64_t* tableFoundOut,
                              TableHandleReleaseFn releaseFn,
                              TableHandleAssignFn assignFn) noexcept {
    (void)releaseFn;  // TableHandleAssign (+0x009B30D0) calls TableHandleRelease (+0x009B31B0) internally on replace.
    uint64_t inHandle = 0ull;
    const bool hasIn = readTableHandleSEH(tableHandleInOut, inHandle);
    const uint64_t specificIn = (hasIn && isSpecificTextTableHandle(inHandle)) ? inHandle : 0ull;

    uint64_t prevFound = 0ull;
    const bool hasFound = readTableHandleSEH(tableFoundOut, prevFound);
    const uint64_t specificFound = (hasFound && isSpecificTextTableHandle(prevFound)) ? prevFound : 0ull;

    updateTableFoundOutSEH(tableFoundOut, specificIn, assignFn);
    updateTableHandleInOutSEH(tableHandleInOut, (specificFound != 0ull) ? specificFound : kAnyTextTableId);
}

const SyntheticTextEntry* lookupLabelWithSubstitution(
    const TextPack& pack,
    uint32_t labelHash,
    uint8_t exactHash,
    ResolveSubstitutionFn resolveFn,
    const uint32_t* condMaskPtr,
    uint32_t* outResolvedHash) noexcept {
    uint32_t resolvedHash = labelHash;
    if (exactHash == 0u && resolveFn != nullptr && condMaskPtr != nullptr) {
        resolvedHash = resolveSubstitutionHashSEH(resolveFn, labelHash, condMaskPtr);
    }
    if (outResolvedHash) *outResolvedHash = resolvedHash;

    if (resolvedHash != labelHash) {
        if (const SyntheticTextEntry* subHit = pack.findLabelEntry(resolvedHash)) {
            return subHit;
        }
    }
    return pack.findLabelEntry(labelHash);
}

// ---- Public Memory & PE Locator Helpers -------------------------------------------------------
bool readablePtr(const void* ptr, size_t len) noexcept {
    const uintptr_t addr = reinterpret_cast<uintptr_t>(ptr);
    if (addr < 0x10000u || len == 0u || addr + len < addr) return false;
    const uintptr_t end = addr + len;
    uintptr_t cur = addr;
    MEMORY_BASIC_INFORMATION mi{};
    while (cur < end) {
        if (!VirtualQuery(reinterpret_cast<const void*>(cur), &mi, sizeof(mi))) return false;
        if (mi.State != MEM_COMMIT) return false;
        if (mi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) return false;
        const DWORD prot = mi.Protect & 0xFFu;
        const bool isReadable =
            (prot == PAGE_READONLY || prot == PAGE_READWRITE || prot == PAGE_WRITECOPY ||
             prot == PAGE_EXECUTE_READ || prot == PAGE_EXECUTE_READWRITE || prot == PAGE_EXECUTE_WRITECOPY);
        if (!isReadable) return false;
        const uintptr_t regEnd = reinterpret_cast<uintptr_t>(mi.BaseAddress) + mi.RegionSize;
        if (regEnd <= cur) return false;
        cur = regEnd;
    }
    return true;
}

bool matchGamePe1021(const uint8_t* base) noexcept {
    const uintptr_t addr = reinterpret_cast<uintptr_t>(base);
    if (!base || addr > UINTPTR_MAX - kRvaFindEntry) return false;
    if (!readablePtr(base, sizeof(IMAGE_DOS_HEADER))) return false;
    if (!matchGamePeHeadersSEH(base)) return false;
    // Require .text at CTextDatabase::FindEntry to be committed & readable before returning gameBase.
    return readablePtr(base + kRvaFindEntry, sizeof(kPrologueFindEntry));
}

uint8_t* locateGameBase1021(std::wstring* outModuleName, bool allowVirtualQueryFallback) noexcept {
    using EnumModsFn    = BOOL(WINAPI*)(HANDLE, HMODULE*, DWORD, LPDWORD);
    using GetBaseNameFn = DWORD(WINAPI*)(HANDLE, HMODULE, LPWSTR, DWORD);

    const HMODULE k32 = GetModuleHandleW(L"kernel32.dll");
    if (k32) {
        const auto pEnum = reinterpret_cast<EnumModsFn>(GetProcAddress(k32, "K32EnumProcessModules"));
        const auto pName = reinterpret_cast<GetBaseNameFn>(GetProcAddress(k32, "K32GetModuleBaseNameW"));
        if (pEnum) {
            HMODULE mods[1024]{};
            DWORD bytes = 0;
            const HANDLE proc = GetCurrentProcess();
            if (pEnum(proc, mods, sizeof(mods), &bytes)) {
                const DWORD count = (std::min)(bytes / static_cast<DWORD>(sizeof(HMODULE)), DWORD{1024});
                for (DWORD i = 0; i < count; ++i) {
                    auto* b = reinterpret_cast<uint8_t*>(mods[i]);
                    if (matchGamePe1021(b)) {
                        if (outModuleName && pName) {
                            wchar_t nm[MAX_PATH]{};
                            if (pName(proc, mods[i], nm, MAX_PATH) > 0) *outModuleName = nm;
                        }
                        return b;
                    }
                }
            }
        }
    }

    if (!allowVirtualQueryFallback) return nullptr;

    // Fallback: prefer MEM_IMAGE regions first, then non-MEM_IMAGE mapped PE images.
    if (uint8_t* img = walkVirtualQueryForPe(true)) {
        if (outModuleName) *outModuleName = L"<mem-image>";
        return img;
    }
    if (uint8_t* mapped = walkVirtualQueryForPe(false)) {
        if (outModuleName) *outModuleName = L"<mapped-image>";
        return mapped;
    }
    return nullptr;
}

// ---- Hook Lifecycle ---------------------------------------------------------------------------
int installAll(uint8_t* gameBase, const Config& cfg, const TextPack* pack,
               AsyncHarvester* harvester, LogFn logFn,
               sf::ArabicFontBankCache* fontBankCache,
               const wchar_t* dumpAllOutPath,
               const wchar_t* dumpCompleteOutPath) {
    bool expected = false;
    if (!g_installLocked.compare_exchange_strong(expected, true, std::memory_order_acq_rel)) {
        if (logFn) logFn("Hook install skipped: already installed or in progress");
        return 0;
    }

    g_gameBase          = gameBase;
    g_pack              = pack;
    g_harvester         = harvester;
    g_fontBankCache     = fontBankCache;
    g_sfRt               = sf::SfFontRuntimeFns{};
    g_resolveSub         = nullptr;
    g_subCondMaskPtr     = nullptr;
    g_tableHandleAssign  = nullptr;
    g_tableHandleRelease = nullptr;
    g_log                = logFn;
    g_translateMenus    = cfg.translateMenus;
    g_translateSubs     = cfg.translateSubtitles;
    g_dumpUntranslated  = cfg.dumpUntranslated;
    g_dumpAllTables     = cfg.dumpAllLoadedTables && (dumpAllOutPath != nullptr && dumpAllOutPath[0] != L'\0');
    g_dumpAllPath       = g_dumpAllTables ? std::wstring(dumpAllOutPath) : std::wstring{};
    g_dumpAllGameTables = false;
    g_fullDumpThreadId.store(0u, std::memory_order_release);
    g_findEntryCalls.store(0u, std::memory_order_relaxed);
    g_dumpPassDone.store(0u, std::memory_order_relaxed);
    g_dumpPass1TickMs.store(0u, std::memory_order_relaxed);
    g_injectFonts       = false;
    g_probeFonts        = cfg.probeFonts;

    if (!gameBase || !matchGamePe1021(gameBase)) {
        emitLog("Hook install aborted: PE fingerprint mismatch (expected SizeOfImage=0x%08X, TS=0x%08X)",
                kExpectedImageSize, kExpectedTimeStamp);
        g_installLocked.store(false, std::memory_order_release);
        return 0;
    }

    if (cfg.translateMenus || cfg.dumpUntranslated) {
        const uintptr_t baseAddr = reinterpret_cast<uintptr_t>(gameBase);
        if (baseAddr <= UINTPTR_MAX - kRvaSubCondMask - sizeof(uint32_t)) {
            const uint8_t* pSubFn   = gameBase + kRvaResolveSubstitution;
            const uint8_t* pSubCnt  = gameBase + kRvaSubMapNumGroups;
            const uint8_t* pSubGrp  = gameBase + kRvaSubMapGroups;
            const uint8_t* pSubMask = gameBase + kRvaSubCondMask;
            if (readablePtr(pSubFn, sizeof(kPrologueResolveSubstitution)) &&
                readablePtr(pSubCnt, sizeof(uint32_t)) &&
                readablePtr(pSubGrp, sizeof(void*)) &&
                readablePtr(pSubMask, sizeof(uint32_t)) &&
                std::memcmp(pSubFn, kPrologueResolveSubstitution, sizeof(kPrologueResolveSubstitution)) == 0) {
                g_resolveSub     = reinterpret_cast<ResolveSubstitutionFn>(const_cast<uint8_t*>(pSubFn));
                g_subCondMaskPtr = reinterpret_cast<const uint32_t*>(pSubMask);
                emitLog("[Substitutions] Verified TextDB_ResolveSubstitution @ game+0x037582F0 (condMask=+0x%08llX)",
                        static_cast<unsigned long long>(kRvaSubCondMask));
            } else {
                emitLog("[Substitutions] DISABLED: TextDB_ResolveSubstitution prologue mismatch (falling back to direct labelHash)");
            }
        }
    }

    if (cfg.translateMenus) {
        const uintptr_t baseAddr = reinterpret_cast<uintptr_t>(gameBase);
        if (baseAddr <= UINTPTR_MAX - kRvaTableHandleAssign - sizeof(kPrologueTableHandleAssign)) {
            const uint8_t* pAssignFn = gameBase + kRvaTableHandleAssign;
            if (readablePtr(pAssignFn, sizeof(kPrologueTableHandleAssign)) &&
                std::memcmp(pAssignFn, kPrologueTableHandleAssign, sizeof(kPrologueTableHandleAssign)) == 0) {
                g_tableHandleAssign = reinterpret_cast<TableHandleAssignFn>(const_cast<uint8_t*>(pAssignFn));
                emitLog("[FindEntry] Verified TableHandleAssign @ game+0x%08llX",
                        static_cast<unsigned long long>(kRvaTableHandleAssign));
            } else {
                emitLog("[FindEntry] WARNING: TableHandleAssign prologue mismatch (fail-closed; preserving existing specific tableFoundOut only)");
            }
        }
        if (baseAddr <= UINTPTR_MAX - kRvaTableHandleRelease - sizeof(kPrologueTableHandleRelease)) {
            const uint8_t* pRelFn = gameBase + kRvaTableHandleRelease;
            if (readablePtr(pRelFn, sizeof(kPrologueTableHandleRelease)) &&
                std::memcmp(pRelFn, kPrologueTableHandleRelease, sizeof(kPrologueTableHandleRelease)) == 0) {
                g_tableHandleRelease = reinterpret_cast<TableHandleReleaseFn>(const_cast<uint8_t*>(pRelFn));
                emitLog("[FindEntry] Verified TableHandleRelease @ game+0x%08llX",
                        static_cast<unsigned long long>(kRvaTableHandleRelease));
            } else {
                emitLog("[FindEntry] WARNING: TableHandleRelease prologue mismatch (fail-closed)");
            }
        }
    }

    if (cfg.dumpAllGameTables && dumpCompleteOutPath && dumpCompleteOutPath[0] != L'\0') {
        dumper::StreamingRuntimeFns srt{};
        if (dumper::resolveStreamingRuntime1021(gameBase, srt) &&
            g_fullDumper.init(srt, std::wstring(dumpCompleteOutPath), logFn, cfg.fullDumpBootDelayMs, 20ull)) {
            g_dumpAllGameTables = true;
            emitLog("[FullGameDump] Verified GTA VI 1.0.2.1 streaming helpers (16 tables/wave, bootDelay=%llums -> dumped_gxt2_complete.tsv)",
                    static_cast<unsigned long long>(cfg.fullDumpBootDelayMs));
        } else {
            emitLog("[FullGameDump] DISABLED: streaming helper signature verification failed (fail-closed)");
        }
    }

    if (cfg.injectFonts && fontBankCache && fontBankCache->isReady()) {
        if (sf::resolveScaleformRuntime1021(gameBase, g_sfRt)) {
            g_injectFonts = true;
            emitLog("[FontInject] Verified Scaleform 1.0.2.1 helpers (AddRef=+0x%llX Release=+0x%llX UnregCache=+0x%llX)",
                    static_cast<unsigned long long>(kRvaSfAddRef),
                    static_cast<unsigned long long>(kRvaSfRelease),
                    static_cast<unsigned long long>(kRvaSfUnregisterFontCache));
        } else {
            emitLog("[FontInject] DISABLED: Scaleform helper RVA signature mismatch (fail-closed)");
        }
    }

    struct PendingInstall {
        InlineHook*    slot;
        const char*    name;
        uint64_t       rva;
        const uint8_t* prologue;
        size_t         len;
        void*          detour;
        bool           want;
    };

    const PendingInstall plan[4] = {
        {&g_hkFindEntry, "CTextDatabase::FindEntry", kRvaFindEntry,
         kPrologueFindEntry, sizeof(kPrologueFindEntry),
         reinterpret_cast<void*>(&hkFindEntry),
         cfg.translateMenus || cfg.dumpUntranslated || g_dumpAllTables || g_dumpAllGameTables},
        {&g_hkSubCtor, "CSubtitleItem::ctor", kRvaSubtitleCtor,
         kPrologueSubtitleCtor, sizeof(kPrologueSubtitleCtor),
         reinterpret_cast<void*>(&hkSubtitleCtor), cfg.translateSubtitles},
        {&g_hkLoadFont, "ScaleformStore::LoadFont", kRvaScaleformLoadFt,
         kPrologueScaleformLoadFont, sizeof(kPrologueScaleformLoadFont),
         reinterpret_cast<void*>(&hkScaleformLoadFont), cfg.probeFonts},
        {&g_hkFindFont, "FontLib::FindFont", kRvaFontLibFindFont,
         kPrologueFontLibFindFont, sizeof(kPrologueFontLibFindFont),
         reinterpret_cast<void*>(&hkFontLibFindFont), g_injectFonts || cfg.probeFonts},
    };

    // 1. Stage all trampolines while slab is PAGE_READWRITE.
    bool staged[4]{};
    bool anyStaged = false;
    for (int i = 0; i < 4; ++i) {
        if (!plan[i].want) continue;
        uint8_t* dummy = nullptr;
        if (stageTrampoline(*plan[i].slot, plan[i].name, gameBase + plan[i].rva,
                            plan[i].prologue, plan[i].len, dummy)) {
            staged[i] = true;
            anyStaged = true;
        }
    }
    if (!anyStaged) {
        g_installLocked.store(false, std::memory_order_release);
        return 0;
    }

    // 2. Flip trampoline slab strictly to PAGE_EXECUTE_READ (never RWX!).
    sealTrampolineSlabRX();

    // 3. Enable detours & patch targets under thread-freeze RIP safety.
    g_hooksEnabled.store(true, std::memory_order_release);
    int installedCount = 0;
    for (int i = 0; i < 4; ++i) {
        if (!staged[i]) continue;
        uint8_t patch[kMaxPrologue]{};
        writeAbsJump(patch, plan[i].len, reinterpret_cast<uint64_t>(plan[i].detour));
        if (patchBytesWithThreadFreeze(plan[i].slot->target, patch, plan[i].len)) {
            plan[i].slot->installed = true;
            ++installedCount;
            emitLog("[%s] HOOKED @ game+0x%08llX (%zuB PIC trampoline -> %p)",
                    plan[i].name, static_cast<unsigned long long>(plan[i].rva),
                    plan[i].len, plan[i].slot->trampoline);
        } else {
            emitLog("[%s] FAIL: thread-freeze patch failed @ game+0x%08llX",
                    plan[i].name, static_cast<unsigned long long>(plan[i].rva));
        }
    }
    return installedCount;
}

void shutdownAll(bool fromDllDetach) {
    g_hooksEnabled.store(false, std::memory_order_seq_cst);

    if (!fromDllDetach) {
        InlineHook* all[4] = {&g_hkFindEntry, &g_hkSubCtor, &g_hkLoadFont, &g_hkFindFont};
        for (InlineHook* hk : all) {
            if (hk->installed && hk->target) {
                if (patchBytesWithThreadFreeze(hk->target, hk->origBytes, hk->prologueLen)) {
                    hk->installed = false;
                }
            }
        }
    }

    // Bounded lock-free drain (<= 25 ms via QPC, zero syscalls/locks under loader lock).
    LARGE_INTEGER freq{}, start{}, now{};
    QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&start);
    const int64_t maxTicks = (freq.QuadPart > 0) ? (freq.QuadPart / 40) : 250000;
    while (g_inHook.load(std::memory_order_acquire) > 0) {
        _mm_pause();
        QueryPerformanceCounter(&now);
        if (now.QuadPart - start.QuadPart >= maxTicks) break;
    }

    if (!fromDllDetach && g_dumpAllGameTables) {
        // Acquire g_fullDumpBusy (bounded ~50 ms wait) so abortAndReleaseAll() never races an in-flight tick().
        LARGE_INTEGER dumpFreq{}, dumpStart{}, dumpNow{};
        QueryPerformanceFrequency(&dumpFreq);
        QueryPerformanceCounter(&dumpStart);
        const int64_t dumpWaitTicks = (dumpFreq.QuadPart > 0) ? (dumpFreq.QuadPart / 20) : 500000;
        bool dumpAcquired = false;
        for (;;) {
            if (!g_fullDumpBusy.test_and_set(std::memory_order_acquire)) {
                dumpAcquired = true;
                break;
            }
            _mm_pause();
            QueryPerformanceCounter(&dumpNow);
            if (dumpNow.QuadPart - dumpStart.QuadPart >= dumpWaitTicks) break;
        }
        if (dumpAcquired) {
            struct DumpFlagGuard {
                std::atomic_flag& f;
                ~DumpFlagGuard() noexcept { f.clear(std::memory_order_release); }
            } dumpGuard{g_fullDumpBusy};
            g_fullDumper.abortAndReleaseAll();
            g_fullDumpThreadId.store(0u, std::memory_order_release);
        }
    }
}

}  // namespace av::hooks
