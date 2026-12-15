#pragma once
// ArabicVice - Native GTA VI (1.0.2.1 / Build 1794606036) Arabic Localization Engine
#include <cstdint>

namespace av {

inline constexpr const char* kVersion      = "0.5.3";
inline constexpr const char* kProductName  = "ArabicVice";
inline constexpr const char* kProductTitle = "ArabicVice v0.5.3 (GTA VI 1.0.2.1 Native Arabic Engine)";

// Verified GTA VI 1.0.2.1 (Xbox Series / Larp) PE identity
inline constexpr uint32_t kExpectedImageSize = 0x0B06D000u;
inline constexpr uint32_t kExpectedTimeStamp = 0x6AF783D4u;  // 1794606036

// Verified binary RVAs on game_scarlett_master.exe (1.0.2.1)
inline constexpr uint64_t kRvaFindEntry               = 0x037580D0ull;  // CTextDatabase::FindEntry (16B PIC)
inline constexpr uint64_t kRvaTableHandleAssign       = 0x009B30D0ull;  // TableHandleAssign(uint64_t* dst, uint64_t newHandle, uint32_t flags)
inline constexpr uint64_t kRvaTableHandleRelease      = 0x009B31B0ull;  // TableHandleRelease(uint64_t* handlePtr)
inline constexpr uint64_t kRvaResolveSubstitution     = 0x037582F0ull;  // TextDB_ResolveSubstitution(uint32_t* out, uint32_t hash, const uint32_t* condMask)
inline constexpr uint64_t kRvaSubMapNumGroups         = 0x0AB444E8ull;  // platform:/data/substitutions.zmt SwissTable numGroups (.data)
inline constexpr uint64_t kRvaSubMapGroups            = 0x0AB444F0ull;  // platform:/data/substitutions.zmt SwissTable groups (stride 0x190, .data)
inline constexpr uint64_t kRvaSubCondMask             = 0x0AB444F8ull;  // Live substitution condition bitmask (.data)
inline constexpr uint64_t kRvaSubtitleCtor            = 0x027F72B0ull;  // CSubtitleItem::ctor (15B PIC)
inline constexpr uint64_t kRvaScaleformLoadFt         = 0x05A7E4C0ull;  // ScaleformStore::LoadFont (18B PIC)
inline constexpr uint64_t kRvaFontLibFindFont         = 0x018A1310ull;  // Scaleform GFx::FontLib::FindFont (16B PIC)
inline constexpr uint64_t kRvaSfAddRef                = 0x0503E5B0ull;  // Scaleform RefCountImplCore::AddRef
inline constexpr uint64_t kRvaSfRelease               = 0x0503E5C0ull;  // Scaleform RefCountImplCore::Release
inline constexpr uint64_t kRvaSfUnregisterFontCache   = 0x05A11BD0ull;  // Scaleform FontCacheHandleRef::Unregister
inline constexpr uint64_t kRvaTextMetaDataStore       = 0x0AB44380ull;  // RAGE 9 g_TextMetaDataStore (.data)
inline constexpr uint64_t kRvaTextStoreBaseIndex      = 0x0AB44388ull;  // RAGE 9 g_TextMetaDataStore streaming baseIndex (.data)
inline constexpr uint64_t kRvaTextMetaDataStoreVtable = 0x061CF6B0ull;  // RAGE 9 TextMetaDataStore vtable (.rdata)
inline constexpr uint64_t kRvaMountedTextPacksCount   = 0x0AB4446Cull;  // RAGE 9 g_MountedTextPacks.count (.data)
inline constexpr uint64_t kRvaTableNameMapGroups      = 0x0AB44488ull;  // RAGE 9 g_TableNameMap.numGroups (.data)
inline constexpr uint64_t kRvaTableNameMapCount       = 0x0AB4448Cull;  // RAGE 9 g_TableNameMap.count (.data)
inline constexpr uint64_t kRvaTableNameMapPtr         = 0x0AB44490ull;  // RAGE 9 g_TableNameMap.groups (stride 0xD0, .data)
inline constexpr uint64_t kRvaResolveStrIndex         = 0x03758580ull;  // CTextDB_ResolveStrIndex(uint32_t* out, uint32_t assetHash)
inline constexpr uint64_t kRvaStrRequestRequest       = 0x04FEFC40ull;  // strRequest::Request(uint32_t* req, uint32_t strIdx, uint32_t flags)
inline constexpr uint64_t kRvaStrRequestHasLoaded     = 0x04E7AC10ull;  // strRequest::HasLoaded(uint32_t* req)
inline constexpr uint64_t kRvaStrRequestRelease       = 0x04FEFC30ull;  // strRequest::Release(uint32_t* req)
inline constexpr uint64_t kRvaGetSlotObject           = 0x004FFEF0ull;  // static CTextStore::GetSlotObject(uint32_t slotIdx) -> pTextMap*

// Any-table handle that marks an ITextEntry lookup as loaded in 1.0.2.1
inline constexpr uint64_t kAnyTextTableId     = 0xFFFFFFFEA5B67FD4ull;

}  // namespace av
