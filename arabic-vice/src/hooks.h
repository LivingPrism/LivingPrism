#pragma once
// ArabicVice - Pre-Boot PE Locator, Fail-Closed PIC Trampolines & GTA VI 1.0.2.1 Detours
#include <windows.h>
#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>

#include "config.h"
#include "scaleform_font.h"
#include "text_pack.h"
#include "version.h"

namespace av::hooks {

// Logger callback signature wired by dllmain.cpp.
using LogFn = void(*)(const char* fmt, ...);

// Readability check advancing by VirtualQuery region size (never page-by-page).
bool readablePtr(const void* ptr, size_t len) noexcept;

// Checks PE DOS/NT headers (SEH-guarded, 64-bit magic, SizeOfImage=0x0B06D000, TS=0x6AF783D4)
// and verifies .text at CTextDatabase::FindEntry is committed and readable.
bool matchGamePe1021(const uint8_t* base) noexcept;

// Locates GTA VI 1.0.2.1 image via K32EnumProcessModules (zero psapi.dll import) + optional VirtualQuery fallback.
uint8_t* locateGameBase1021(std::wstring* outModuleName = nullptr,
                            bool allowVirtualQueryFallback = true) noexcept;

// Lock-free subtitle ring buffer capacity (raised to 2048 in v0.5.0 so long shaped Arabic lines never truncate).
inline constexpr size_t kSubRingCap = 2048;

// Binary-verified GTA VI 1.0.2.1 TextDB_ResolveSubstitution @ game+0x037582F0:
//   void __fastcall TextDB_ResolveSubstitution(uint32_t* outResolvedHash,
//                                              uint32_t  labelHash,
//                                              const uint32_t* condMaskPtr);
using ResolveSubstitutionFn = void (__fastcall*)(uint32_t* outResolvedHash,
                                                 uint32_t  labelHash,
                                                 const uint32_t* condMaskPtr);

// Binary-verified GTA VI 1.0.2.1 TableHandleAssign @ game+0x009B30D0:
//   uint8_t __fastcall TableHandleAssign(uint64_t* dst, uint64_t newHandle, uint32_t flags);
// Exact helper invoked by CTextDatabase::FindEntry (+0x0375829E) with flags=0:
// no-op when *dst == newHandle; otherwise calls TableHandleRelease(dst), writes *dst = newHandle,
// and AddRefs newHandle when valid && != kAnyTextTableId.
using TableHandleAssignFn = uint8_t (__fastcall*)(uint64_t* dst, uint64_t newHandle, uint32_t flags);

// Binary-verified GTA VI 1.0.2.1 TableHandleRelease @ game+0x009B31B0:
//   void __fastcall TableHandleRelease(uint64_t* handlePtr);
using TableHandleReleaseFn = void (__fastcall*)(uint64_t* handlePtr);

// Verified 1.0.2.1 expected PIC prologues (exposed for offline/unit verification).
extern const uint8_t kPrologueFindEntry[16];
extern const uint8_t kPrologueTableHandleAssign[20];
extern const uint8_t kPrologueTableHandleRelease[18];
extern const uint8_t kPrologueResolveSubstitution[16];
extern const uint8_t kPrologueSubtitleCtor[15];
extern const uint8_t kPrologueScaleformLoadFont[18];
extern const uint8_t kPrologueFontLibFindFont[16];

// Binary-verified RAGE 9 text table handle validity check (matches IsValidHandle @ 0x053E9EA0):
// valid iff low32 != 0 && high32 != 0xFFFFFFFF.
inline bool isValidTextTableHandle(uint64_t handle) noexcept {
    return (handle & 0xFFFFFFFFu) != 0u && (handle >> 32) != 0xFFFFFFFFu;
}

// Returns true iff handle identifies a specific text table (valid and NOT kAnyTextTableId).
inline bool isSpecificTextTableHandle(uint64_t handle) noexcept {
    return isValidTextTableHandle(handle) && handle != kAnyTextTableId;
}

// Preserves valid caller *tableHandleInOut (initializing invalid handles to a specific found handle
// if available, else kAnyTextTableId), and preserves/copies a specific loaded table handle into
// *tableFoundOut rather than downgrading it to kAnyTextTableId (which would make IsTableLoaded @
// +0x0511F050 return 0 and blank out UI text whenever any unrelated table is streaming).
// Refcount-exact: calls TableHandleAssign (+0x009B30D0, flags=0) inside SEH only when copying a
// different specific handle from *tableHandleInOut into *tableFoundOut; falls back to kAnyTextTableId
// only when neither handle is a specific loaded table handle (or when assignFn is unavailable/faults
// and *tableFoundOut holds no specific handle).
void applyFindEntryHitHandles(uint64_t* tableHandleInOut,
                              uint64_t* tableFoundOut,
                              TableHandleReleaseFn releaseFn,
                              TableHandleAssignFn assignFn = nullptr) noexcept;

// Resolves labelHash via platform:/data/substitutions.zmt when exactHash == 0, checks pack for
// the substituted resolvedHash FIRST, and falls back to direct labelHash only on miss.
// Hot-path safe: O(1), zero heap allocations, SEH-guarded against invalid pointers.
const SyntheticTextEntry* lookupLabelWithSubstitution(
    const TextPack& pack,
    uint32_t labelHash,
    uint8_t exactHash,
    ResolveSubstitutionFn resolveFn,
    const uint32_t* condMaskPtr,
    uint32_t* outResolvedHash = nullptr) noexcept;

// Strips a leading colored speaker prefix ("~HC_0x...~<speaker>:~s~ <body>" or "~...~<speaker>:~s~ <body>")
// before subtitle harvester hashing & logging so clean English body lines are captured
// (zero VisualRtl Arabic speaker pollution in untranslated_subtitles.tsv).
// Returns a suffix view of raw (preserving NUL-termination when raw is NUL-terminated), or raw unchanged.
std::string_view stripSubtitleSpeakerPrefix(std::string_view raw) noexcept;

// Strips any colored speaker prefix, skips already-Arabic lines, and pushes clean English body to harvester.
bool harvestUntranslatedSubtitle(AsyncHarvester& harvester, const char* rawUtf8) noexcept;

// Installs active hooks according to Config against verified gameBase.
// Returns count of successfully installed hooks.
int installAll(uint8_t* gameBase, const Config& cfg, const TextPack* pack,
               AsyncHarvester* harvester, LogFn logFn,
               sf::ArabicFontBankCache* fontBankCache = nullptr,
               const wchar_t* dumpAllOutPath = nullptr,
               const wchar_t* dumpCompleteOutPath = nullptr);

// Loader-lock-safe shutdown: disables detours wait-free and drains brief in-flight count.
void shutdownAll(bool fromDllDetach);

}  // namespace av::hooks
