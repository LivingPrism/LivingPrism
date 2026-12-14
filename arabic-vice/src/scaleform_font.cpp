// ArabicVice - Phase-1 In-RAM Scaleform 4.x Composite Render::Font Arabic Glyph Injector
#include "scaleform_font.h"

#include <algorithm>
#include <cmath>
#include <cstring>
#include <new>

#include "hooks.h"
#include "version.h"

namespace av::sf {

// Binary-verified leading bytes in game_scarlett_master.exe (1.0.2.1 / TS 0x6AF783D4):
//   0x0503E5B0 AddRef              : lock inc dword ptr [rcx+8]; ret
//   0x0503E5C0 Release             : lock dec dword ptr [rcx+8]; jz +1; ret
//   0x05A11BD0 UnregisterFontCache : push rsi; sub rsp, 0x20; xor esi, esi; xchg [rcx], rsi
const uint8_t kSigSfAddRef[5] = {0xF0, 0xFF, 0x41, 0x08, 0xC3};
const uint8_t kSigSfRelease[7] = {0xF0, 0xFF, 0x49, 0x08, 0x74, 0x01, 0xC3};
const uint8_t kSigSfUnregisterFontCache[9] = {0x56, 0x48, 0x83, 0xEC, 0x20, 0x31, 0xF6, 0x48, 0x87};

namespace {

constexpr uint32_t kCompositeMagic = 0x41564654u;  // "AVFT"
constexpr float    kMinScale       = 0.70f;
constexpr float    kMaxScale       = 1.25f;
constexpr float    kScaleStep      = 0.05f;

std::mutex g_wrapMtx;

inline bool isArabicOrFormatCode(unsigned code) noexcept {
    return (code >= 0x0600u && code <= 0x06FFu) ||
           (code >= 0xFE70u && code <= 0xFEFFu) ||
           (code >= 0x200Cu && code <= 0x200Fu);
}

// ---- Scaleform::Render::ShapeDataInterface 11-Slot Vtable Implementation ----------------------
void* __fastcall shapeScalarDeletingDtor(ArabicGlyphShape* self, unsigned /*deleteFlags*/) noexcept {
    // Permanent glyph shapes are owned by immutable ArabicFontBank; never freed by Scaleform.
    return self;
}

bool __fastcall shapeIsEmpty(const ArabicGlyphShape* self) noexcept {
    return !self || !self->opsData || self->opsCount == 0u;
}

unsigned __fastcall shapeGetFillStyleCount(const ArabicGlyphShape*) noexcept {
    return 0u;
}

unsigned __fastcall shapeGetStrokeStyleCount(const ArabicGlyphShape*) noexcept {
    return 0u;
}

void __fastcall shapeGetFillStyle(const ArabicGlyphShape*, unsigned, void*) noexcept {}

void __fastcall shapeGetStrokeStyle(const ArabicGlyphShape*, unsigned, void*) noexcept {}

unsigned __fastcall shapeGetStartingPos(const ArabicGlyphShape*) noexcept {
    return 0u;
}

void __fastcall shapeRewind(ArabicGlyphShape*) noexcept {}

uint32_t __fastcall shapeStartPath(const ArabicGlyphShape* self, SfShapePosInfo* pos,
                                   float* coord, uint32_t* styles) noexcept {
    if (!self || !pos || !coord || !styles || !self->opsData) return kShapeEndShape;
    const uint32_t n = self->opsCount;
    uint32_t idx = pos->pos;
    while (idx < n && self->opsData[idx].kind != font::PathOpKind::MoveTo) {
        ++idx;
    }
    if (idx >= n) {
        pos->pos = n;
        return kShapeEndShape;
    }
    coord[0]  = self->opsData[idx].x;
    coord[1]  = self->opsData[idx].y;
    styles[0] = 1u;  // FillStyle0 = 1 (glyph solid fill)
    styles[1] = 0u;  // FillStyle1 = 0
    styles[2] = 0u;  // LineStyle  = 0
    pos->pos  = idx + 1u;
    return kShapeNewPath;
}

uint32_t __fastcall shapeReadEdge(const ArabicGlyphShape* self, SfShapePosInfo* pos,
                                  float* coord) noexcept {
    if (!self || !pos || !coord || !self->opsData) return kEdgeEndPath;
    const uint32_t idx = pos->pos;
    if (idx >= self->opsCount) return kEdgeEndPath;

    const font::PathOp& op = self->opsData[idx];
    switch (op.kind) {
        case font::PathOpKind::MoveTo:
            // Do NOT consume MoveTo; next StartPath() starts the following contour here.
            return kEdgeEndPath;
        case font::PathOpKind::Close:
            pos->pos = idx + 1u;
            return kEdgeEndPath;
        case font::PathOpKind::LineTo:
            coord[0] = op.x;
            coord[1] = op.y;
            pos->pos = idx + 1u;
            return kEdgeLineTo;
        case font::PathOpKind::QuadTo:
            coord[0] = op.cx;
            coord[1] = op.cy;
            coord[2] = op.x;
            coord[3] = op.y;
            pos->pos = idx + 1u;
            return kEdgeQuadTo;
        default:
            pos->pos = idx + 1u;
            return kEdgeEndPath;
    }
}

void __fastcall shapeSkipPathData(const ArabicGlyphShape* self, SfShapePosInfo* pos) noexcept {
    float tmp[4]{};
    while (shapeReadEdge(self, pos, tmp) != kEdgeEndPath) {}
}

const void* const kArabicGlyphShapeVtable[11] = {
    reinterpret_cast<const void*>(&shapeScalarDeletingDtor),     // +0x00 slot 0
    reinterpret_cast<const void*>(&shapeIsEmpty),                // +0x08 slot 1
    reinterpret_cast<const void*>(&shapeGetFillStyleCount),      // +0x10 slot 2
    reinterpret_cast<const void*>(&shapeGetStrokeStyleCount),    // +0x18 slot 3
    reinterpret_cast<const void*>(&shapeGetFillStyle),           // +0x20 slot 4
    reinterpret_cast<const void*>(&shapeGetStrokeStyle),         // +0x28 slot 5
    reinterpret_cast<const void*>(&shapeGetStartingPos),         // +0x30 slot 6
    reinterpret_cast<const void*>(&shapeRewind),                 // +0x38 slot 7
    reinterpret_cast<const void*>(&shapeStartPath),              // +0x40 slot 8
    reinterpret_cast<const void*>(&shapeReadEdge),               // +0x48 slot 9
    reinterpret_cast<const void*>(&shapeSkipPathData),           // +0x50 slot 10
};

// ---- Scaleform::Render::Font 23-Slot Composite Vtable Implementation --------------------------
using GetNameFn                  = const char* (__fastcall*)(const SfRenderFontBase*);
using GetGlyphIndexFn            = int         (__fastcall*)(const SfRenderFontBase*, uint16_t);
using GetAdvanceFn               = float       (__fastcall*)(const SfRenderFontBase*, unsigned);
using GetKerningFn               = float       (__fastcall*)(const SfRenderFontBase*, unsigned, unsigned);
using GetGlyphDimFn              = float       (__fastcall*)(const SfRenderFontBase*, unsigned);
using GetGlyphBoundsFn           = SfRectF*    (__fastcall*)(const SfRenderFontBase*, unsigned, SfRectF*);
using IsHintedFn                 = bool        (__fastcall*)(const SfRenderFontBase*, unsigned, unsigned);
using GetTextureGlyphFn          = const void* (__fastcall*)(const SfRenderFontBase*, unsigned);
using GetTextureGlyphDataFn      = void*       (__fastcall*)(const SfRenderFontBase*);
using SetTextureGlyphDataFn      = void        (__fastcall*)(SfRenderFontBase*, void*);
using GetTextureMaxHeightFn      = float       (__fastcall*)(const SfRenderFontBase*);
using GetPermanentGlyphShapeFn   = const void* (__fastcall*)(const SfRenderFontBase*, unsigned);
using GetTemporaryGlyphShapeFn   = bool        (__fastcall*)(const SfRenderFontBase*, unsigned, unsigned, void*);
using GetGlyphRasterFn           = bool        (__fastcall*)(const SfRenderFontBase*, unsigned, unsigned, void*);
using GetCharValueFn             = int         (__fastcall*)(const SfRenderFontBase*, unsigned);
using GetGlyphShapeCountFn       = unsigned    (__fastcall*)(const SfRenderFontBase*);
using HasVectorOrRasterGlyphsFn  = bool        (__fastcall*)(const SfRenderFontBase*);
using GetCharRangesFn            = void*       (__fastcall*)(const SfRenderFontBase*, void*);
using GetNominalDimFn            = float       (__fastcall*)(const SfRenderFontBase*);

inline const BankGlyph* findSynthetic(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (!self || !self->bank) return nullptr;
    return self->bank->glyphBySyntheticIndex(glyphIndex);
}

// Slot 0 (+0x00): ScalarDeletingDtor — MUST unregister FontCache (+0x28) BEFORE releasing inner & deleting self!
void* __fastcall sfScalarDeletingDtor(ArabicCompositeFont* self, unsigned deleteFlags) noexcept {
    if (!self) return nullptr;
    if (self->rt.unregisterCache) {
        self->rt.unregisterCache(reinterpret_cast<uint8_t*>(self) + 0x28);
    }
    if (self->inner && self->rt.release) {
        SfRenderFontBase* inner = self->inner;
        self->inner = nullptr;
        self->rt.release(inner);
    }
    if ((deleteFlags & 1u) != 0u) {
        delete self;
    }
    return self;
}

// Slot 1 (+0x08): GetName
const char* __fastcall sfGetName(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return "";
    return reinterpret_cast<GetNameFn>(self->inner->vtable[1])(self->inner);
}

// Slot 2 (+0x10): GetGlyphIndex
int __fastcall sfGetGlyphIndex(const ArabicCompositeFont* self, uint16_t code) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return -1;
    const int orig = reinterpret_cast<GetGlyphIndexFn>(self->inner->vtable[2])(self->inner, code);
    if (orig >= 0) return orig;
    if (self->bank) {
        const int32_t idx = self->bank->findIndex(code);
        if (idx >= 0) return static_cast<int>(kArabicGlyphBase + static_cast<uint32_t>(idx));
    }
    return -1;
}

// Slot 3 (+0x18): GetAdvance
float __fastcall sfGetAdvance(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) return g->advanceX;
    if (!self || !self->inner || !self->inner->vtable) return 0.0f;
    return reinterpret_cast<GetAdvanceFn>(self->inner->vtable[3])(self->inner, glyphIndex);
}

// Slot 4 (+0x20): GetKerningAdjustment
float __fastcall sfGetKerningAdjustment(const ArabicCompositeFont* self,
                                        unsigned lastCode, unsigned thisCode) noexcept {
    if (isArabicOrFormatCode(lastCode) || isArabicOrFormatCode(thisCode)) return 0.0f;
    if (!self || !self->inner || !self->inner->vtable) return 0.0f;
    return reinterpret_cast<GetKerningFn>(self->inner->vtable[4])(self->inner, lastCode, thisCode);
}

// Slot 5 (+0x28): GetGlyphWidth
float __fastcall sfGetGlyphWidth(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) {
        return g->bounds.x2 - g->bounds.x1;
    }
    if (!self || !self->inner || !self->inner->vtable) return 0.0f;
    return reinterpret_cast<GetGlyphDimFn>(self->inner->vtable[5])(self->inner, glyphIndex);
}

// Slot 6 (+0x30): GetGlyphHeight
float __fastcall sfGetGlyphHeight(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) {
        return g->bounds.y2 - g->bounds.y1;
    }
    if (!self || !self->inner || !self->inner->vtable) return 0.0f;
    return reinterpret_cast<GetGlyphDimFn>(self->inner->vtable[6])(self->inner, glyphIndex);
}

// Slot 7 (+0x38): GetGlyphBounds
SfRectF* __fastcall sfGetGlyphBounds(const ArabicCompositeFont* self,
                                     unsigned glyphIndex, SfRectF* prect) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) {
        if (prect) *prect = g->bounds;
        return prect;
    }
    if (!self || !self->inner || !self->inner->vtable) {
        if (prect) *prect = SfRectF{};
        return prect;
    }
    return reinterpret_cast<GetGlyphBoundsFn>(self->inner->vtable[7])(self->inner, glyphIndex, prect);
}

// Slot 8 (+0x40): IsHintedVectorGlyph
bool __fastcall sfIsHintedVectorGlyph(const ArabicCompositeFont* self,
                                      unsigned glyphIndex, unsigned hintedSize) noexcept {
    if (findSynthetic(self, glyphIndex)) return false;
    if (!self || !self->inner || !self->inner->vtable) return false;
    return reinterpret_cast<IsHintedFn>(self->inner->vtable[8])(self->inner, glyphIndex, hintedSize);
}

// Slot 9 (+0x48): IsHintedRasterGlyph
bool __fastcall sfIsHintedRasterGlyph(const ArabicCompositeFont* self,
                                      unsigned glyphIndex, unsigned hintedSize) noexcept {
    if (findSynthetic(self, glyphIndex)) return false;
    if (!self || !self->inner || !self->inner->vtable) return false;
    return reinterpret_cast<IsHintedFn>(self->inner->vtable[9])(self->inner, glyphIndex, hintedSize);
}

// Slot 10 (+0x50): GetTextureGlyph — CRITICAL: nullptr for synthetic Arabic so even baked-atlas fonts use slot 14!
const void* __fastcall sfGetTextureGlyph(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (findSynthetic(self, glyphIndex)) return nullptr;
    if (!self || !self->inner || !self->inner->vtable) return nullptr;
    return reinterpret_cast<GetTextureGlyphFn>(self->inner->vtable[10])(self->inner, glyphIndex);
}

// Slot 11 (+0x58): GetTextureGlyphData
void* __fastcall sfGetTextureGlyphData(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return nullptr;
    return reinterpret_cast<GetTextureGlyphDataFn>(self->inner->vtable[11])(self->inner);
}

// Slot 12 (+0x60): SetTextureGlyphData
void __fastcall sfSetTextureGlyphData(ArabicCompositeFont* self, void* pdata) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return;
    reinterpret_cast<SetTextureGlyphDataFn>(self->inner->vtable[12])(self->inner, pdata);
}

// Slot 13 (+0x68): GetTextureGlyphMaxHeight
float __fastcall sfGetTextureGlyphMaxHeight(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return 0.0f;
    return reinterpret_cast<GetTextureMaxHeightFn>(self->inner->vtable[13])(self->inner);
}

// Slot 14 (+0x70): GetPermanentGlyphShape — CRITICAL: returns raw non-AddRef'd ArabicGlyphShape* in RAX!
const void* __fastcall sfGetPermanentGlyphShape(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) {
        return &g->shape;
    }
    if (!self || !self->inner || !self->inner->vtable) return nullptr;
    return reinterpret_cast<GetPermanentGlyphShapeFn>(self->inner->vtable[14])(self->inner, glyphIndex);
}

// Slot 15 (+0x78): GetTemporaryGlyphShape
bool __fastcall sfGetTemporaryGlyphShape(const ArabicCompositeFont* self, unsigned glyphIndex,
                                         unsigned glyphSize, void* pshape) noexcept {
    if (findSynthetic(self, glyphIndex)) return false;
    if (!self || !self->inner || !self->inner->vtable) return false;
    return reinterpret_cast<GetTemporaryGlyphShapeFn>(self->inner->vtable[15])(
        self->inner, glyphIndex, glyphSize, pshape);
}

// Slot 16 (+0x80): GetGlyphRaster
bool __fastcall sfGetGlyphRaster(const ArabicCompositeFont* self, unsigned glyphIndex,
                                 unsigned hintedSize, void* praster) noexcept {
    if (findSynthetic(self, glyphIndex)) return false;
    if (!self || !self->inner || !self->inner->vtable) return false;
    return reinterpret_cast<GetGlyphRasterFn>(self->inner->vtable[16])(
        self->inner, glyphIndex, hintedSize, praster);
}

// Slot 17 (+0x88): GetCharValue
int __fastcall sfGetCharValue(const ArabicCompositeFont* self, unsigned glyphIndex) noexcept {
    if (const BankGlyph* g = findSynthetic(self, glyphIndex)) {
        return static_cast<int>(g->codepoint);
    }
    if (!self || !self->inner || !self->inner->vtable) return -1;
    return reinterpret_cast<GetCharValueFn>(self->inner->vtable[17])(self->inner, glyphIndex);
}

// Slot 18 (+0x90): GetGlyphShapeCount
unsigned __fastcall sfGetGlyphShapeCount(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return 0u;
    return reinterpret_cast<GetGlyphShapeCountFn>(self->inner->vtable[18])(self->inner);
}

// Slot 19 (+0x98): HasVectorOrRasterGlyphs
bool __fastcall sfHasVectorOrRasterGlyphs(const ArabicCompositeFont* self) noexcept {
    if (self && self->bank && self->bank->glyphCount() > 0u) return true;
    if (!self || !self->inner || !self->inner->vtable) return false;
    return reinterpret_cast<HasVectorOrRasterGlyphsFn>(self->inner->vtable[19])(self->inner);
}

// Slot 20 (+0xA0): GetCharRanges (Win64 sret in RDX, returns RDX in RAX)
void* __fastcall sfGetCharRanges(const ArabicCompositeFont* self, void* outSfStringSret) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return outSfStringSret;
    return reinterpret_cast<GetCharRangesFn>(self->inner->vtable[20])(self->inner, outSfStringSret);
}

// Slot 21 (+0xA8): GetNominalGlyphWidth
float __fastcall sfGetNominalGlyphWidth(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return 512.0f;
    return reinterpret_cast<GetNominalDimFn>(self->inner->vtable[21])(self->inner);
}

// Slot 22 (+0xB0): GetNominalGlyphHeight
float __fastcall sfGetNominalGlyphHeight(const ArabicCompositeFont* self) noexcept {
    if (!self || !self->inner || !self->inner->vtable) return 1024.0f;
    return reinterpret_cast<GetNominalDimFn>(self->inner->vtable[22])(self->inner);
}

const void* const kArabicCompositeFontVtable[23] = {
    reinterpret_cast<const void*>(&sfScalarDeletingDtor),       // +0x00 slot 0
    reinterpret_cast<const void*>(&sfGetName),                  // +0x08 slot 1
    reinterpret_cast<const void*>(&sfGetGlyphIndex),            // +0x10 slot 2
    reinterpret_cast<const void*>(&sfGetAdvance),               // +0x18 slot 3
    reinterpret_cast<const void*>(&sfGetKerningAdjustment),     // +0x20 slot 4
    reinterpret_cast<const void*>(&sfGetGlyphWidth),            // +0x28 slot 5
    reinterpret_cast<const void*>(&sfGetGlyphHeight),           // +0x30 slot 6
    reinterpret_cast<const void*>(&sfGetGlyphBounds),           // +0x38 slot 7
    reinterpret_cast<const void*>(&sfIsHintedVectorGlyph),      // +0x40 slot 8
    reinterpret_cast<const void*>(&sfIsHintedRasterGlyph),      // +0x48 slot 9
    reinterpret_cast<const void*>(&sfGetTextureGlyph),          // +0x50 slot 10
    reinterpret_cast<const void*>(&sfGetTextureGlyphData),      // +0x58 slot 11
    reinterpret_cast<const void*>(&sfSetTextureGlyphData),      // +0x60 slot 12
    reinterpret_cast<const void*>(&sfGetTextureGlyphMaxHeight), // +0x68 slot 13
    reinterpret_cast<const void*>(&sfGetPermanentGlyphShape),   // +0x70 slot 14
    reinterpret_cast<const void*>(&sfGetTemporaryGlyphShape),   // +0x78 slot 15
    reinterpret_cast<const void*>(&sfGetGlyphRaster),           // +0x80 slot 16
    reinterpret_cast<const void*>(&sfGetCharValue),             // +0x88 slot 17
    reinterpret_cast<const void*>(&sfGetGlyphShapeCount),       // +0x90 slot 18
    reinterpret_cast<const void*>(&sfHasVectorOrRasterGlyphs),  // +0x98 slot 19
    reinterpret_cast<const void*>(&sfGetCharRanges),            // +0xA0 slot 20
    reinterpret_cast<const void*>(&sfGetNominalGlyphWidth),     // +0xA8 slot 21
    reinterpret_cast<const void*>(&sfGetNominalGlyphHeight),    // +0xB0 slot 22
};

// ---- SEH Leaf Helpers (zero C++ unwind objects inside __try) ----------------------------------
__declspec(noinline)
bool readFontResourceInnerSEH(const void* fontResource, SfRenderFontBase** outInner) noexcept {
    if (!fontResource || !outInner || reinterpret_cast<uintptr_t>(fontResource) < 0x10000u) return false;
    *outInner = nullptr;
    __try {
        *outInner = *reinterpret_cast<SfRenderFontBase* const*>(
            static_cast<const uint8_t*>(fontResource) + 0x18);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outInner = nullptr;
        return false;
    }
}

__declspec(noinline)
bool readFontMetaSEH(const SfRenderFontBase* inner, SfRenderFontBase* outCopy) noexcept {
    if (!inner || !outCopy || reinterpret_cast<uintptr_t>(inner) < 0x10000u) return false;
    __try {
        outCopy->vtable   = inner->vtable;
        outCopy->ascent   = inner->ascent;
        outCopy->descent  = inner->descent;
        outCopy->leading  = inner->leading;
        outCopy->flags    = inner->flags;
        outCopy->caseTops = inner->caseTops;
        return outCopy->vtable != nullptr && reinterpret_cast<uintptr_t>(outCopy->vtable) >= 0x10000u;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return false;
    }
}

__declspec(noinline)
bool readFontGlyphShapeCountSEH(const SfRenderFontBase* inner, unsigned* outCount) noexcept {
    if (!inner || !outCount || reinterpret_cast<uintptr_t>(inner) < 0x10000u) return false;
    *outCount = 0u;
    __try {
        if (!inner->vtable || reinterpret_cast<uintptr_t>(inner->vtable) < 0x10000u) return false;
        auto fn = reinterpret_cast<GetGlyphShapeCountFn>(inner->vtable[18]);
        if (!fn || reinterpret_cast<uintptr_t>(fn) < 0x10000u) return false;
        *outCount = fn(inner);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outCount = 0u;
        return false;
    }
}

__declspec(noinline)
bool casSwapFontResourceInnerSEH(void* fontResource, SfRenderFontBase* expectedInner,
                                 SfRenderFontBase* newWrapper, SfRenderFontBase** outPrev) noexcept {
    if (!fontResource || !outPrev || reinterpret_cast<uintptr_t>(fontResource) < 0x10000u) return false;
    *outPrev = nullptr;
    __try {
        PVOID prev = InterlockedCompareExchangePointer(
            reinterpret_cast<PVOID volatile*>(static_cast<uint8_t*>(fontResource) + 0x18),
            static_cast<PVOID>(newWrapper),
            static_cast<PVOID>(expectedInner));
        *outPrev = static_cast<SfRenderFontBase*>(prev);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *outPrev = nullptr;
        return false;
    }
}

}  // namespace

// ---- Public Vtable Accessors ------------------------------------------------------------------
const void* const* arabicCompositeFontVtable() noexcept {
    return kArabicCompositeFontVtable;
}

const void* const* arabicGlyphShapeVtable() noexcept {
    return kArabicGlyphShapeVtable;
}

// ---- ArabicFontBank ---------------------------------------------------------------------------
ArabicFontBank::ArabicFontBank() {
    idx0600_.fill(-1);
    idxFE70_.fill(-1);
    idx200C_.fill(-1);
}

bool ArabicFontBank::buildFromGlyphTable(const font::ArabicGlyphTable& table, float scale) {
    opArena_.clear();
    glyphs_.clear();
    idx0600_.fill(-1);
    idxFE70_.fill(-1);
    idx200C_.fill(-1);

    if (!std::isfinite(scale) || scale <= 0.05f || scale > 4.0f) scale = 1.0f;
    scale_ = scale;

    const std::vector<uint32_t> targetCps = font::ArabicGlyphTable::standardArabicCodepoints();

    // Pass 1: count exact total PathOps so opArena_ never reallocates after pointers are assigned.
    size_t totalOps = 0;
    size_t validGlyphs = 0;
    for (uint32_t cp : targetCps) {
        if (const font::GlyphOutline* g = table.findGlyph(cp)) {
            totalOps += g->ops.size();
            ++validGlyphs;
        }
    }
    if (validGlyphs == 0) return false;

    opArena_.reserve(totalOps);
    glyphs_.reserve(validGlyphs + 4u);

    struct PendingOpRange {
        size_t   offset = 0;
        uint32_t count  = 0;
    };
    std::vector<PendingOpRange> ranges;
    ranges.reserve(validGlyphs + 4u);

    for (uint32_t cp : targetCps) {
        if (glyphs_.size() + 4u >= kMaxSyntheticGlyphs) break;
        const font::GlyphOutline* g = table.findGlyph(cp);
        if (!g) continue;

        const size_t opOff = opArena_.size();
        for (const font::PathOp& op : g->ops) {
            font::PathOp scaledOp = op;
            scaledOp.cx *= scale;
            scaledOp.cy *= scale;
            scaledOp.x  *= scale;
            scaledOp.y  *= scale;
            opArena_.push_back(scaledOp);
        }

        BankGlyph bg{};
        bg.shape.vtable   = kArabicGlyphShapeVtable;
        bg.shape.refCount = 0x40000000L;
        bg.shape.opsCount = static_cast<uint32_t>(g->ops.size());
        bg.codepoint      = cp;
        bg.advanceX       = std::isfinite(g->advanceX) ? (g->advanceX * scale) : 0.0f;
        if (g->hasGeometry()) {
            bg.bounds.x1 = g->bboxMinX * scale;
            bg.bounds.y1 = g->bboxMinY * scale;
            bg.bounds.x2 = g->bboxMaxX * scale;
            bg.bounds.y2 = g->bboxMaxY * scale;
        }

        const int32_t slotIdx = static_cast<int32_t>(glyphs_.size());
        glyphs_.push_back(bg);
        ranges.push_back(PendingOpRange{opOff, static_cast<uint32_t>(g->ops.size())});

        if (cp >= 0x0600u && cp <= 0x06FFu) {
            idx0600_[cp - 0x0600u] = slotIdx;
        } else if (cp >= 0xFE70u && cp <= 0xFEFFu) {
            idxFE70_[cp - 0xFE70u] = slotIdx;
        }
    }

    // Add 4 dedicated empty zero-width format glyphs (U+200C ZWNJ, U+200D ZWJ, U+200E LRM, U+200F RLM)
    // so Scaleform never draws missing-glyph tofu boxes for invisible Unicode directional/join marks!
    for (uint32_t k = 0; k < 4u; ++k) {
        BankGlyph zw{};
        zw.shape.vtable   = kArabicGlyphShapeVtable;
        zw.shape.refCount = 0x40000000L;
        zw.shape.opsData  = nullptr;
        zw.shape.opsCount = 0u;
        zw.bounds         = SfRectF{0.0f, 0.0f, 0.0f, 0.0f};
        zw.advanceX       = 0.0f;
        zw.codepoint      = 0x200Cu + k;
        const int32_t slotIdx = static_cast<int32_t>(glyphs_.size());
        glyphs_.push_back(zw);
        ranges.push_back(PendingOpRange{0u, 0u});
        idx200C_[k] = slotIdx;
    }

    // Pass 2: fix up immutable pointers into frozen opArena_.
    const font::PathOp* basePtr = opArena_.data();
    for (size_t i = 0; i < glyphs_.size(); ++i) {
        glyphs_[i].shape.opsData = (ranges[i].count > 0u) ? (basePtr + ranges[i].offset) : nullptr;
    }
    return !glyphs_.empty();
}

int32_t ArabicFontBank::findIndex(uint16_t code) const noexcept {
    if (code >= 0x0600u && code <= 0x06FFu) return idx0600_[code - 0x0600u];
    if (code >= 0xFE70u && code <= 0xFEFFu) return idxFE70_[code - 0xFE70u];
    if (code >= 0x200Cu && code <= 0x200Fu) return idx200C_[code - 0x200Cu];
    return -1;
}

const BankGlyph* ArabicFontBank::glyphBySyntheticIndex(unsigned glyphIndex) const noexcept {
    if (glyphIndex < kArabicGlyphBase || glyphIndex >= 0xFFFFu) return nullptr;
    const size_t idx = static_cast<size_t>(glyphIndex - kArabicGlyphBase);
    return (idx < glyphs_.size()) ? &glyphs_[idx] : nullptr;
}

// ---- ArabicFontBankCache ----------------------------------------------------------------------
bool ArabicFontBankCache::init(const font::ArabicGlyphTable* sourceTable) {
    std::lock_guard<std::mutex> lk(mtx_);
    ready_.store(false, std::memory_order_release);
    source_ = sourceTable;
    for (auto& b : buckets_) b.reset();
    if (!source_ || source_->nonEmptyCount() == 0u) return false;

    // Eagerly build the 1.00x default bucket (index 6: 0.70 + 6 * 0.05 = 1.00).
    constexpr size_t kUnitBucket = 6u;
    auto bank = std::make_unique<ArabicFontBank>();
    if (!bank->buildFromGlyphTable(*source_, 1.0f)) return false;
    buckets_[kUnitBucket] = std::move(bank);
    ready_.store(true, std::memory_order_release);
    return true;
}

const ArabicFontBank* ArabicFontBankCache::getForAscent(float innerAscent, float* outScale) {
    if (!ready_.load(std::memory_order_acquire) || !source_) return nullptr;

    float desiredScale = 1.0f;
    const float refAscent = source_->ascent();
    if (std::isfinite(innerAscent) && innerAscent >= 200.0f && innerAscent <= 2048.0f &&
        std::isfinite(refAscent) && refAscent >= 200.0f) {
        desiredScale = innerAscent / refAscent;
    }
    desiredScale = (std::max)(kMinScale, (std::min)(kMaxScale, desiredScale));

    const long rawBucket = std::lround((desiredScale - kMinScale) / kScaleStep);
    const size_t bucket = static_cast<size_t>((std::max)(0L, (std::min)(static_cast<long>(kNumBuckets - 1), rawBucket)));
    const float quantizedScale = kMinScale + static_cast<float>(bucket) * kScaleStep;
    if (outScale) *outScale = quantizedScale;

    std::lock_guard<std::mutex> lk(mtx_);
    if (!buckets_[bucket]) {
        auto bank = std::make_unique<ArabicFontBank>();
        if (!bank->buildFromGlyphTable(*source_, quantizedScale)) {
            if (outScale) *outScale = 1.0f;
            return buckets_[6u].get();
        }
        buckets_[bucket] = std::move(bank);
    }
    return buckets_[bucket].get();
}

// ---- Runtime RVA Verification -----------------------------------------------------------------
bool resolveScaleformRuntime1021(uint8_t* gameBase, SfFontRuntimeFns& outRt) noexcept {
    outRt = SfFontRuntimeFns{};
    const uintptr_t baseAddr = reinterpret_cast<uintptr_t>(gameBase);
    if (!gameBase || baseAddr > UINTPTR_MAX - kRvaSfUnregisterFontCache) return false;
    uint8_t* pAddRef = gameBase + kRvaSfAddRef;
    uint8_t* pRel    = gameBase + kRvaSfRelease;
    uint8_t* pUnreg  = gameBase + kRvaSfUnregisterFontCache;

    if (!hooks::readablePtr(pAddRef, sizeof(kSigSfAddRef)) ||
        !hooks::readablePtr(pRel,    sizeof(kSigSfRelease)) ||
        !hooks::readablePtr(pUnreg,  sizeof(kSigSfUnregisterFontCache))) {
        return false;
    }
    if (std::memcmp(pAddRef, kSigSfAddRef, sizeof(kSigSfAddRef)) != 0 ||
        std::memcmp(pRel,    kSigSfRelease, sizeof(kSigSfRelease)) != 0 ||
        std::memcmp(pUnreg,  kSigSfUnregisterFontCache, sizeof(kSigSfUnregisterFontCache)) != 0) {
        return false;
    }

    outRt.addRef          = reinterpret_cast<SfFontRuntimeFns::AddRefFn>(pAddRef);
    outRt.release         = reinterpret_cast<SfFontRuntimeFns::ReleaseFn>(pRel);
    outRt.unregisterCache = reinterpret_cast<SfFontRuntimeFns::UnregisterCacheFn>(pUnreg);
    return true;
}

// ---- Idempotent Thread-Safe FontResource::pFont (+0x18) Wrapper -------------------------------
WrapResult wrapFontResource(void* fontResource, const SfFontRuntimeFns& rt,
                            ArabicFontBankCache& cache) noexcept {
    WrapResult res{};
    if (!fontResource) {
        res.status = WrapStatus::SkippedNull;
        return res;
    }
    if (!rt.valid() || !cache.isReady()) {
        res.status = WrapStatus::SkippedNotReady;
        return res;
    }

    // Lock-free fast path: already wrapped fonts return immediately with zero mutex contention!
    SfRenderFontBase* fastInner = nullptr;
    if (!readFontResourceInnerSEH(fontResource, &fastInner)) {
        res.status = WrapStatus::FailedSEH;
        return res;
    }
    if (!fastInner) {
        res.status = WrapStatus::SkippedNull;
        return res;
    }
    SfRenderFontBase fastMeta{};
    if (!readFontMetaSEH(fastInner, &fastMeta)) {
        res.status = WrapStatus::FailedSEH;
        return res;
    }
    if (fastMeta.vtable == kArabicCompositeFontVtable) {
        res.status      = WrapStatus::AlreadyWrapped;
        res.innerAscent = fastMeta.ascent;
        return res;
    }

    try {
        std::lock_guard<std::mutex> lk(g_wrapMtx);

        // Re-read under lock to guarantee strict idempotency across racing FontLib::FindFont threads.
        SfRenderFontBase* inner = nullptr;
        if (!readFontResourceInnerSEH(fontResource, &inner)) {
            res.status = WrapStatus::FailedSEH;
            return res;
        }
        if (!inner) {
            res.status = WrapStatus::SkippedNull;
            return res;
        }
        SfRenderFontBase meta{};
        if (!readFontMetaSEH(inner, &meta)) {
            res.status = WrapStatus::FailedSEH;
            return res;
        }
        if (meta.vtable == kArabicCompositeFontVtable) {
            res.status      = WrapStatus::AlreadyWrapped;
            res.innerAscent = meta.ascent;
            return res;
        }

        // Future CJK safety: skip wrapping if inner font already uses glyph indices >= 0xE000.
        unsigned innerGlyphCount = 0u;
        if (!readFontGlyphShapeCountSEH(inner, &innerGlyphCount)) {
            res.status = WrapStatus::FailedSEH;
            return res;
        }
        if (innerGlyphCount >= kArabicGlyphBase) {
            res.status      = WrapStatus::SkippedTooManyGlyphs;
            res.innerAscent = meta.ascent;
            return res;
        }

        float appliedScale = 1.0f;
        const ArabicFontBank* bank = cache.getForAscent(meta.ascent, &appliedScale);
        if (!bank || bank->glyphCount() == 0u) {
            res.status = WrapStatus::SkippedNotReady;
            return res;
        }

        auto* wrapper = new (std::nothrow) ArabicCompositeFont();
        if (!wrapper) {
            res.status = WrapStatus::FailedAlloc;
            return res;
        }

        wrapper->base.vtable       = kArabicCompositeFontVtable;
        wrapper->base.refCount     = 1L;
        wrapper->base._pad0C       = 0u;
        wrapper->base.ascent       = meta.ascent;
        wrapper->base.descent      = meta.descent;
        wrapper->base.leading      = meta.leading;
        wrapper->base.flags        = meta.flags;
        wrapper->base.caseTops     = meta.caseTops;
        wrapper->base._pad24       = 0u;
        wrapper->base.pCacheMgr    = nullptr;  // CRITICAL: freshly unregistered in FontCache
        wrapper->base.pCacheHandle = nullptr;  // CRITICAL: freshly unregistered in FontCache
        wrapper->inner             = inner;
        wrapper->bank              = bank;
        wrapper->rt                = rt;
        wrapper->magic             = kCompositeMagic;

        // AddRef inner BEFORE swapping into FontResource+0x18 so inner stays alive throughout.
        rt.addRef(inner);

        SfRenderFontBase* prev = nullptr;
        if (!casSwapFontResourceInnerSEH(fontResource, inner, &wrapper->base, &prev)) {
            rt.release(inner);
            delete wrapper;
            res.status = WrapStatus::FailedSEH;
            return res;
        }
        if (prev != inner) {
            // Concurrent writer changed FontResource+0x18 first — clean up cleanly without corrupting it!
            rt.release(inner);
            delete wrapper;
            res.status = WrapStatus::FailedCasRace;
            return res;
        }

        // Release FontResource's previous reference to inner (wrapper now owns 1 AddRef'd reference).
        rt.release(inner);

        res.status       = WrapStatus::Wrapped;
        res.innerAscent  = meta.ascent;
        res.appliedScale = appliedScale;
        res.glyphCount   = bank->glyphCount();
        return res;
    } catch (...) {
        res.status = WrapStatus::FailedAlloc;
        return res;
    }
}

}  // namespace av::sf
