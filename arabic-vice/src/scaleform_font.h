#pragma once
// ArabicVice - Phase-1 In-RAM Scaleform 4.x Composite Render::Font Arabic Glyph Injector
// Binary-verified ABI for GTA VI 1.0.2.1 (Build 1794606036, SizeOfImage=0x0B06D000).
//
// Wraps Scaleform FontResource::pFont (+0x18) idempotently with ArabicCompositeFont:
//   - All Latin / existing glyphs delegate untouched to the original inner Render::Font*.
//   - Missing Arabic glyphs (U+0600..U+06FF, U+FE70..U+FEFF) and zero-width format chars
//     (U+200C..U+200F) resolve in O(1) to synthetic indices 0xE000 + idx (< 0xFFFF).
//   - GetTextureGlyph returns nullptr for synthetic Arabic indices so even baked-atlas fonts
//     fall through cleanly to GetPermanentGlyphShape -> Scaleform vector tessellator!
#include <windows.h>
#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <vector>

#include "gdi_font.h"

namespace av::sf {

// Synthetic Arabic glyph index range: [0xE000 .. 0xFFFE] (strictly < 0xFFFF invalid sentinel).
inline constexpr uint32_t kArabicGlyphBase    = 0xE000u;
inline constexpr uint32_t kMaxSyntheticGlyphs = 0x1FFEu;

// Scaleform ShapeDataInterface::StartPath / ReadEdge return codes
inline constexpr uint32_t kShapeEndShape = 0u;
inline constexpr uint32_t kShapeNewPath  = 1u;
inline constexpr uint32_t kEdgeEndPath   = 0u;
inline constexpr uint32_t kEdgeLineTo    = 1u;
inline constexpr uint32_t kEdgeQuadTo    = 2u;

// ---- Binary-Verified GTA VI 1.0.2.1 Scaleform 4.x ABI Structs ---------------------------------
struct SfRectF {
    float x1 = 0.0f;
    float y1 = 0.0f;
    float x2 = 0.0f;
    float y2 = 0.0f;
};
static_assert(sizeof(SfRectF) == 0x10);

// Scaleform::Render::ShapePosInfo (sizeof = 0x38). Only `pos` (+0x00) is owned by ShapeDataInterface.
struct SfShapePosInfo {
    uint32_t pos = 0u;      // +0x00 (initialized from GetStartingPos() == 0)
    uint8_t  pad[0x34]{};   // +0x04..+0x37 (caller-owned Scaleform scratch; never touched by us)
};
static_assert(sizeof(SfShapePosInfo) == 0x38);
static_assert(offsetof(SfShapePosInfo, pos) == 0x00);

// Scaleform::Render::Font base object layout (sizeof = 0x38, 23 virtual slots +0x00..+0xB0).
struct SfRenderFontBase {
    const void* const* vtable       = nullptr;  // +0x00 (23 virtual slots)
    volatile long      refCount     = 1L;       // +0x08 (RefCountImplCore::RefCount)
    uint32_t           _pad0C       = 0u;       // +0x0C
    float              ascent       = 0.0f;     // +0x10 (1024-EM, positive above baseline)
    float              descent      = 0.0f;     // +0x14 (1024-EM, positive below baseline)
    float              leading      = 0.0f;     // +0x18 (1024-EM)
    uint32_t           flags        = 0u;       // +0x1C (Render::Font::FontFlags)
    uint32_t           caseTops     = 0u;       // +0x20 (int16 lowerCaseTop + int16 upperCaseTop)
    uint32_t           _pad24       = 0u;       // +0x24
    void*              pCacheMgr    = nullptr;  // +0x28 (FontCacheHandleRef::pCacheMgr; MUST init nullptr!)
    void*              pCacheHandle = nullptr;  // +0x30 (FontCacheHandleRef::pHandle; MUST init nullptr!)
};
static_assert(sizeof(SfRenderFontBase) == 0x38);
static_assert(offsetof(SfRenderFontBase, vtable)       == 0x00);
static_assert(offsetof(SfRenderFontBase, refCount)     == 0x08);
static_assert(offsetof(SfRenderFontBase, ascent)       == 0x10);
static_assert(offsetof(SfRenderFontBase, descent)      == 0x14);
static_assert(offsetof(SfRenderFontBase, leading)      == 0x18);
static_assert(offsetof(SfRenderFontBase, flags)        == 0x1C);
static_assert(offsetof(SfRenderFontBase, caseTops)     == 0x20);
static_assert(offsetof(SfRenderFontBase, pCacheMgr)    == 0x28);
static_assert(offsetof(SfRenderFontBase, pCacheHandle) == 0x30);

// Runtime Scaleform helpers bound from game_scarlett_master.exe (or mocked in unit tests).
struct SfFontRuntimeFns {
    using AddRefFn          = void (__fastcall*)(void* obj);
    using ReleaseFn         = void (__fastcall*)(void* obj);
    using UnregisterCacheFn = void (__fastcall*)(void* fontPlus0x28);

    AddRefFn          addRef          = nullptr;  // game + 0x0503E5B0
    ReleaseFn         release         = nullptr;  // game + 0x0503E5C0
    UnregisterCacheFn unregisterCache = nullptr;  // game + 0x05A11BD0

    bool valid() const noexcept { return addRef != nullptr && release != nullptr && unregisterCache != nullptr; }
};

// Standard-layout ShapeDataInterface implementation returned raw by GetPermanentGlyphShape (slot 14).
// Owned permanently by ArabicFontBank; 100% stateless & thread-safe (cursor lives in caller's SfShapePosInfo::pos).
struct ArabicGlyphShape {
    const void* const*  vtable   = nullptr;      // +0x00 (11-slot ShapeDataInterface vtable)
    volatile long       refCount = 0x40000000L;  // +0x08 (immortal refcount; never freed by Scaleform)
    uint32_t            _pad0C   = 0u;           // +0x0C
    const font::PathOp* opsData  = nullptr;      // +0x10 (points into immutable ArabicFontBank::opArena_)
    uint32_t            opsCount = 0u;           // +0x18
    uint32_t            _pad1C   = 0u;           // +0x1C
};
static_assert(sizeof(ArabicGlyphShape) == 0x20);
static_assert(offsetof(ArabicGlyphShape, vtable)   == 0x00);
static_assert(offsetof(ArabicGlyphShape, refCount) == 0x08);
static_assert(offsetof(ArabicGlyphShape, opsData)  == 0x10);
static_assert(offsetof(ArabicGlyphShape, opsCount) == 0x18);

struct BankGlyph {
    ArabicGlyphShape shape{};
    SfRectF          bounds{};
    float            advanceX  = 0.0f;
    uint32_t         codepoint = 0u;
};

// Immutable, lock-free scaled Arabic glyph bank (one per quantized ascent scale bucket).
class ArabicFontBank {
public:
    ArabicFontBank();

    // Builds immutable shapes + metrics from an extracted ArabicGlyphTable scaled uniformly by `scale`.
    bool buildFromGlyphTable(const font::ArabicGlyphTable& table, float scale);

    // O(1) lookup: returns synthetic index in [0 .. glyphCount()-1], or -1 if unsupported.
    int32_t findIndex(uint16_t code) const noexcept;

    // Resolves synthetic glyphIndex (>= 0xE000, < 0xFFFF) to BankGlyph*, or nullptr.
    const BankGlyph* glyphBySyntheticIndex(unsigned glyphIndex) const noexcept;

    size_t glyphCount() const noexcept { return glyphs_.size(); }
    float  scale() const noexcept { return scale_; }

private:
    std::vector<font::PathOp> opArena_;
    std::vector<BankGlyph>    glyphs_;
    std::array<int32_t, 256>  idx0600_{};  // U+0600..U+06FF
    std::array<int32_t, 144>  idxFE70_{};  // U+FE70..U+FEFF
    std::array<int32_t, 4>    idx200C_{};  // U+200C..U+200F (zero-width format chars -> empty shape, no tofu!)
    float                     scale_ = 1.0f;
};

// Thread-safe lazy cache of scaled ArabicFontBank instances quantized to 0.05 steps in [0.70, 1.25].
class ArabicFontBankCache {
public:
    static constexpr size_t kNumBuckets = 16;  // Covers 0.70 .. 1.25 in 0.05 increments (12 buckets used)

    ArabicFontBankCache() = default;
    ArabicFontBankCache(const ArabicFontBankCache&) = delete;
    ArabicFontBankCache& operator=(const ArabicFontBankCache&) = delete;

    // Binds to a permanently-lived ArabicGlyphTable and eagerly builds the 1.00x bank.
    bool init(const font::ArabicGlyphTable* sourceTable);

    bool isReady() const noexcept { return source_ != nullptr && ready_.load(std::memory_order_acquire); }

    // Returns a permanent immutable ArabicFontBank* matched to `innerAscent` (thread-safe).
    const ArabicFontBank* getForAscent(float innerAscent, float* outScale = nullptr);

private:
    const font::ArabicGlyphTable*                 source_ = nullptr;
    std::atomic<bool>                             ready_{false};
    std::mutex                                    mtx_;
    std::array<std::unique_ptr<ArabicFontBank>, kNumBuckets> buckets_{};
};

// Standard-layout Scaleform::Render::Font composite wrapper (base ABI strictly at +0x00..+0x37).
struct ArabicCompositeFont {
    SfRenderFontBase       base{};          // +0x00..+0x37
    SfRenderFontBase*      inner = nullptr; // +0x38 (AddRef'd wrapped original Render::Font*)
    const ArabicFontBank*  bank  = nullptr; // +0x40 (permanent scaled Arabic glyph bank)
    SfFontRuntimeFns       rt{};            // +0x48 (UnregisterCache, AddRef, Release)
    uint32_t               magic = 0x41564654u;  // "AVFT"
    uint32_t               _pad64 = 0u;
};
static_assert(offsetof(ArabicCompositeFont, base)  == 0x00);
static_assert(offsetof(ArabicCompositeFont, inner) == 0x38);
static_assert(offsetof(ArabicCompositeFont, bank)  == 0x40);
static_assert(offsetof(ArabicCompositeFont, rt)    == 0x48);

// Permanent static vtables (exposed for identity checks & unit tests).
const void* const* arabicCompositeFontVtable() noexcept;
const void* const* arabicGlyphShapeVtable() noexcept;

// Expected leading bytes of Scaleform helper RVAs in game_scarlett_master.exe (1.0.2.1).
extern const uint8_t kSigSfAddRef[5];
extern const uint8_t kSigSfRelease[7];
extern const uint8_t kSigSfUnregisterFontCache[9];

// Verifies all 3 Scaleform helper RVAs in gameBase (fail-closed) and populates outRt.
bool resolveScaleformRuntime1021(uint8_t* gameBase, SfFontRuntimeFns& outRt) noexcept;

enum class WrapStatus : uint8_t {
    Wrapped = 0,
    AlreadyWrapped,
    SkippedNull,
    SkippedNotReady,
    SkippedTooManyGlyphs,
    FailedSEH,
    FailedAlloc,
    FailedCasRace,
};

struct WrapResult {
    WrapStatus status     = WrapStatus::SkippedNull;
    float      innerAscent = 0.0f;
    float      appliedScale = 1.0f;
    size_t     glyphCount  = 0;
};

// Idempotently and thread-safely wraps FontResource::pFont (+0x18) with ArabicCompositeFont.
// Fast-paths already-wrapped FontResources with zero mutex contention.
WrapResult wrapFontResource(void* fontResource, const SfFontRuntimeFns& rt,
                            ArabicFontBankCache& cache) noexcept;

}  // namespace av::sf
