// ArabicVice - Win32 GDI TrueType Arabic Glyph Outline Extractor (GGO_NATIVE | GGO_UNHINTED)
#include "gdi_font.h"

#include <windows.h>
#include <algorithm>
#include <cmath>
#include <cstring>
#include <fstream>
#include <limits>

namespace av::font {
namespace {

inline float fixedToFloat(FIXED fx) noexcept {
    return static_cast<float>(fx.value) + static_cast<float>(fx.fract) / 65536.0f;
}

inline uint16_t readBe16(const uint8_t* p) noexcept {
    return static_cast<uint16_t>((static_cast<uint16_t>(p[0]) << 8) | p[1]);
}

inline uint32_t readBe32(const uint8_t* p) noexcept {
    return (static_cast<uint32_t>(p[0]) << 24) |
           (static_cast<uint32_t>(p[1]) << 16) |
           (static_cast<uint32_t>(p[2]) << 8)  |
           static_cast<uint32_t>(p[3]);
}

struct PrivateFontGuard {
    std::wstring path;
    bool         added = false;
    ~PrivateFontGuard() {
        if (added && !path.empty()) {
            RemoveFontResourceExW(path.c_str(), FR_PRIVATE, nullptr);
        }
    }
};

// Decodes Win32 GGO_NATIVE TTPOLYGONHEADER + TTPOLYCURVE buffer into exact quadratic Bezier ops.
bool decodeNativeOutline(const uint8_t* buf, size_t len, bool flipY, GlyphOutline& out) {
    out.ops.clear();
    out.contourCount = 0u;
    if (!buf || len < sizeof(TTPOLYGONHEADER)) return false;

    const float ySign = flipY ? -1.0f : 1.0f;
    float minX = (std::numeric_limits<float>::max)();
    float minY = (std::numeric_limits<float>::max)();
    float maxX = (std::numeric_limits<float>::lowest)();
    float maxY = (std::numeric_limits<float>::lowest)();
    bool anyPt = false;

    auto trackPt = [&](float x, float y) {
        if (!anyPt) {
            minX = maxX = x;
            minY = maxY = y;
            anyPt = true;
        } else {
            minX = (std::min)(minX, x);
            minY = (std::min)(minY, y);
            maxX = (std::max)(maxX, x);
            maxY = (std::max)(maxY, y);
        }
    };

    size_t polyOff = 0;
    while (polyOff + sizeof(TTPOLYGONHEADER) <= len) {
        TTPOLYGONHEADER hdr{};
        std::memcpy(&hdr, buf + polyOff, sizeof(hdr));
        if (hdr.dwType != TT_POLYGON_TYPE || hdr.cb < sizeof(TTPOLYGONHEADER) || polyOff + hdr.cb > len) {
            break;
        }
        const float startX = fixedToFloat(hdr.pfxStart.x);
        const float startY = fixedToFloat(hdr.pfxStart.y) * ySign;
        float curX = startX;
        float curY = startY;
        trackPt(startX, startY);
        out.ops.push_back(PathOp{PathOpKind::MoveTo, 0.0f, 0.0f, startX, startY});

        size_t curveOff = polyOff + sizeof(TTPOLYGONHEADER);
        const size_t polyEnd = polyOff + hdr.cb;
        while (curveOff + 4 <= polyEnd) {
            const uint16_t wType = *reinterpret_cast<const uint16_t*>(buf + curveOff);
            const uint16_t cpfx  = *reinterpret_cast<const uint16_t*>(buf + curveOff + 2);
            const size_t ptsOff  = curveOff + 4;
            const size_t ptsBytes = static_cast<size_t>(cpfx) * sizeof(POINTFX);
            if (cpfx == 0 || ptsOff + ptsBytes > polyEnd) break;

            const auto* pts = reinterpret_cast<const POINTFX*>(buf + ptsOff);
            if (wType == TT_PRIM_LINE) {
                for (uint16_t k = 0; k < cpfx; ++k) {
                    const float x = fixedToFloat(pts[k].x);
                    const float y = fixedToFloat(pts[k].y) * ySign;
                    trackPt(x, y);
                    out.ops.push_back(PathOp{PathOpKind::LineTo, 0.0f, 0.0f, x, y});
                    curX = x;
                    curY = y;
                }
            } else if (wType == TT_PRIM_QSPLINE) {
                if (cpfx >= 2) {
                    for (uint16_t k = 0; k + 1 < cpfx; ++k) {
                        const float cx = fixedToFloat(pts[k].x);
                        const float cy = fixedToFloat(pts[k].y) * ySign;
                        float ex = 0.0f;
                        float ey = 0.0f;
                        if (k + 2 == cpfx) {
                            ex = fixedToFloat(pts[k + 1].x);
                            ey = fixedToFloat(pts[k + 1].y) * ySign;
                        } else {
                            ex = 0.5f * (cx + fixedToFloat(pts[k + 1].x));
                            ey = 0.5f * (cy + fixedToFloat(pts[k + 1].y) * ySign);
                        }
                        trackPt(cx, cy);
                        trackPt(ex, ey);
                        out.ops.push_back(PathOp{PathOpKind::QuadTo, cx, cy, ex, ey});
                        curX = ex;
                        curY = ey;
                    }
                } else {
                    const float x = fixedToFloat(pts[0].x);
                    const float y = fixedToFloat(pts[0].y) * ySign;
                    trackPt(x, y);
                    out.ops.push_back(PathOp{PathOpKind::LineTo, 0.0f, 0.0f, x, y});
                    curX = x;
                    curY = y;
                }
            } else if (wType == TT_PRIM_CSPLINE) {
                // Rare cubic spline fallback: connect endpoints cleanly.
                for (uint16_t k = 0; k < cpfx; ++k) {
                    const float x = fixedToFloat(pts[k].x);
                    const float y = fixedToFloat(pts[k].y) * ySign;
                    trackPt(x, y);
                    out.ops.push_back(PathOp{PathOpKind::LineTo, 0.0f, 0.0f, x, y});
                    curX = x;
                    curY = y;
                }
            }
            curveOff = ptsOff + ptsBytes;
        }

        if (std::fabs(curX - startX) > 0.01f || std::fabs(curY - startY) > 0.01f) {
            out.ops.push_back(PathOp{PathOpKind::LineTo, 0.0f, 0.0f, startX, startY});
        }
        out.ops.push_back(PathOp{PathOpKind::Close, 0.0f, 0.0f, startX, startY});
        ++out.contourCount;
        polyOff = polyEnd;
    }

    if (anyPt) {
        out.bboxMinX = minX;
        out.bboxMinY = minY;
        out.bboxMaxX = maxX;
        out.bboxMaxY = maxY;
    }
    return out.contourCount > 0u;
}

}  // namespace

ArabicGlyphTable::ArabicGlyphTable() {
    idx0600_.fill(kInvalidIdx);
    idxFE70_.fill(kInvalidIdx);
}

std::vector<uint32_t> ArabicGlyphTable::standardArabicCodepoints() {
    std::vector<uint32_t> cps;
    cps.reserve(210);

    // Core Arabic punctuation
    cps.push_back(0x060Cu);  // ،
    cps.push_back(0x061Bu);  // ؛
    cps.push_back(0x061Fu);  // ؟

    // Core Arabic letters U+0621..U+063A, U+0640..U+064A
    for (uint32_t cp = 0x0621u; cp <= 0x063Au; ++cp) cps.push_back(cp);
    for (uint32_t cp = 0x0640u; cp <= 0x064Au; ++cp) cps.push_back(cp);

    // Common diacritics (tashkeel) U+064B..U+0652 + superscript alef U+0670
    for (uint32_t cp = 0x064Bu; cp <= 0x0652u; ++cp) cps.push_back(cp);
    cps.push_back(0x0670u);

    // Arabic-Indic digits + percent U+0660..U+066A
    for (uint32_t cp = 0x0660u; cp <= 0x066Au; ++cp) cps.push_back(cp);

    // Arabic Presentation Forms-B: U+FE70..U+FE74, U+FE76..U+FEFC (all 131 valid Pres-B Arabic forms!)
    // Includes every isolated/final/initial/medial form + all 4 Lam-Alef ligatures (U+FEF5..U+FEFC).
    for (uint32_t cp = 0xFE70u; cp <= 0xFE74u; ++cp) cps.push_back(cp);
    for (uint32_t cp = 0xFE76u; cp <= 0xFEFCu; ++cp) cps.push_back(cp);

    return cps;
}

std::wstring ArabicGlyphTable::readTtfFamilyNameW(const std::wstring& ttfPath) {
    if (ttfPath.empty()) return {};
    std::ifstream in(ttfPath, std::ios::binary);
    if (!in) return {};
    std::vector<uint8_t> data((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
    if (data.size() < 12) return {};

    const uint16_t numTables = readBe16(data.data() + 4);
    if (12u + static_cast<size_t>(numTables) * 16u > data.size()) return {};

    uint32_t nameOff = 0u, nameLen = 0u;
    for (uint16_t i = 0; i < numTables; ++i) {
        const uint8_t* rec = data.data() + 12u + static_cast<size_t>(i) * 16u;
        if (std::memcmp(rec, "name", 4) == 0) {
            nameOff = readBe32(rec + 8);
            nameLen = readBe32(rec + 12);
            break;
        }
    }
    if (nameOff == 0u || nameLen < 6u || static_cast<size_t>(nameOff) + nameLen > data.size()) return {};

    const uint8_t* tbl = data.data() + nameOff;
    const uint16_t count = readBe16(tbl + 2);
    const uint16_t strOff = readBe16(tbl + 4);
    if (6u + static_cast<size_t>(count) * 12u > nameLen) return {};

    std::wstring fallback;
    for (uint16_t i = 0; i < count; ++i) {
        const uint8_t* nr = tbl + 6u + static_cast<size_t>(i) * 12u;
        const uint16_t platformId = readBe16(nr + 0);
        const uint16_t nameId     = readBe16(nr + 6);
        const uint16_t length     = readBe16(nr + 8);
        const uint16_t offset     = readBe16(nr + 10);
        if (nameId != 1u || length == 0u) continue;
        const size_t sStart = static_cast<size_t>(strOff) + offset;
        if (sStart + length > nameLen) continue;

        if (platformId == 3u && (length & 1u) == 0u) {  // Windows UTF-16BE
            std::wstring fam;
            fam.reserve(length / 2u);
            for (size_t k = 0; k + 1 < length; k += 2) {
                fam.push_back(static_cast<wchar_t>(readBe16(tbl + sStart + k)));
            }
            if (!fam.empty()) return fam;
        } else if (platformId == 1u && fallback.empty()) {  // Mac Roman ASCII fallback
            for (size_t k = 0; k < length; ++k) {
                const uint8_t ch = tbl[sStart + k];
                if (ch >= 0x20u && ch < 0x7Fu) fallback.push_back(static_cast<wchar_t>(ch));
            }
        }
    }
    return fallback;
}

bool ArabicGlyphTable::loadFromSystemOrFile(const std::wstring& optionalTtfPath,
                                            const std::wstring& familyName,
                                            int emSquare,
                                            bool flipY) {
    glyphs_.clear();
    idx0600_.fill(kInvalidIdx);
    idxFE70_.fill(kInvalidIdx);
    nonEmptyCount_ = 0;
    emSquare_ = (emSquare >= 64 && emSquare <= 4096) ? emSquare : kDefaultEmSquare;
    ascent_ = descent_ = leading_ = 0.0f;
    resolvedFamily_.clear();

    PrivateFontGuard privateFont;
    std::vector<std::wstring> candidates;
    if (!optionalTtfPath.empty() && GetFileAttributesW(optionalTtfPath.c_str()) != INVALID_FILE_ATTRIBUTES) {
        if (AddFontResourceExW(optionalTtfPath.c_str(), FR_PRIVATE, nullptr) > 0) {
            privateFont.path = optionalTtfPath;
            privateFont.added = true;
            const std::wstring parsedFam = readTtfFamilyNameW(optionalTtfPath);
            if (!parsedFam.empty()) candidates.push_back(parsedFam);
        }
    }
    if (!familyName.empty()) candidates.push_back(familyName);
    candidates.push_back(L"Tahoma");
    candidates.push_back(L"Segoe UI");
    candidates.push_back(L"Arial");

    HDC hdc = CreateCompatibleDC(nullptr);
    if (!hdc) return false;
    struct DcGuard {
        HDC h;
        ~DcGuard() { if (h) DeleteDC(h); }
    } dcGuard{hdc};

    const MAT2 identity{{0, 1}, {0, 0}, {0, 0}, {0, 1}};
    const std::vector<uint32_t> targetCps = standardArabicCodepoints();

    for (const std::wstring& cand : candidates) {
        LOGFONTW lf{};
        lf.lfHeight         = -emSquare_;
        lf.lfWeight         = FW_NORMAL;
        lf.lfCharSet        = DEFAULT_CHARSET;
        lf.lfOutPrecision   = OUT_TT_ONLY_PRECIS;
        lf.lfClipPrecision  = CLIP_DEFAULT_PRECIS;
        lf.lfQuality        = NONANTIALIASED_QUALITY;
        lf.lfPitchAndFamily = DEFAULT_PITCH | FF_DONTCARE;
        wcsncpy_s(lf.lfFaceName, cand.c_str(), LF_FACESIZE - 1);

        HFONT hFont = CreateFontIndirectW(&lf);
        if (!hFont) continue;
        HGDIOBJ oldFont = SelectObject(hdc, hFont);
        struct FontGuard {
            HDC hdc;
            HGDIOBJ old;
            HFONT f;
            ~FontGuard() {
                if (hdc && old && old != HGDI_ERROR) SelectObject(hdc, old);
                if (f) DeleteObject(f);
            }
        } fontGuard{hdc, oldFont, hFont};

        // Verify this font actually supports Presentation Forms-B Arabic (check U+FE8D, U+FEE0, U+FEFB).
        const wchar_t probe[3] = {0xFE8Du, 0xFEE0u, 0xFEFBu};
        WORD probeIdx[3]{};
        if (GetGlyphIndicesW(hdc, probe, 3, probeIdx, GGI_MARK_NONEXISTING_GLYPHS) == GDI_ERROR) {
            continue;
        }
        if (probeIdx[0] == 0xFFFFu || probeIdx[1] == 0xFFFFu || probeIdx[2] == 0xFFFFu) {
            continue;
        }

        // Capture actual font metrics.
        TEXTMETRICW tm{};
        if (GetTextMetricsW(hdc, &tm)) {
            ascent_  = static_cast<float>(tm.tmAscent);
            descent_ = static_cast<float>(tm.tmDescent);
            leading_ = static_cast<float>(tm.tmExternalLeading);
        }
        wchar_t actualFace[LF_FACESIZE]{};
        if (GetTextFaceW(hdc, LF_FACESIZE, actualFace) > 0) {
            resolvedFamily_ = actualFace;
        } else {
            resolvedFamily_ = cand;
        }

        std::vector<uint8_t> rawBuf;
        rawBuf.reserve(8192);
        glyphs_.reserve(targetCps.size());

        for (uint32_t cp : targetCps) {
            const wchar_t wch = static_cast<wchar_t>(cp & 0xFFFFu);
            WORD gIdx = 0xFFFFu;
            if (GetGlyphIndicesW(hdc, &wch, 1, &gIdx, GGI_MARK_NONEXISTING_GLYPHS) == GDI_ERROR ||
                gIdx == 0xFFFFu) {
                continue;
            }

            GLYPHMETRICS gm{};
            const DWORD needed = GetGlyphOutlineW(
                hdc, cp, GGO_NATIVE | GGO_UNHINTED, &gm, 0, nullptr, &identity);
            if (needed == GDI_ERROR) continue;

            GlyphOutline go{};
            go.codepoint  = cp;
            go.glyphIndex = gIdx;
            go.advanceX   = static_cast<float>(gm.gmCellIncX);
            go.lsb        = static_cast<float>(gm.gmptGlyphOrigin.x);

            if (needed > 0) {
                rawBuf.resize(needed);
                const DWORD got = GetGlyphOutlineW(
                    hdc, cp, GGO_NATIVE | GGO_UNHINTED, &gm, needed, rawBuf.data(), &identity);
                if (got != GDI_ERROR && got > 0) {
                    if (decodeNativeOutline(rawBuf.data(), got, flipY, go)) {
                        ++nonEmptyCount_;
                    }
                }
            }

            const uint32_t slotIdx = static_cast<uint32_t>(glyphs_.size());
            glyphs_.push_back(std::move(go));
            if (cp >= 0x0600u && cp <= 0x06FFu) {
                idx0600_[cp - 0x0600u] = slotIdx;
            } else if (cp >= 0xFE70u && cp <= 0xFEFFu) {
                idxFE70_[cp - 0xFE70u] = slotIdx;
            }
        }

        if (nonEmptyCount_ >= 100) {
            return true;
        }
        // Font didn't have full Arabic coverage -> clear and try next fallback.
        glyphs_.clear();
        idx0600_.fill(kInvalidIdx);
        idxFE70_.fill(kInvalidIdx);
        nonEmptyCount_ = 0;
    }

    return false;
}

const GlyphOutline* ArabicGlyphTable::findGlyph(uint32_t cp) const noexcept {
    uint32_t idx = kInvalidIdx;
    if (cp >= 0x0600u && cp <= 0x06FFu) {
        idx = idx0600_[cp - 0x0600u];
    } else if (cp >= 0xFE70u && cp <= 0xFEFFu) {
        idx = idxFE70_[cp - 0xFE70u];
    }
    return (idx < glyphs_.size()) ? &glyphs_[idx] : nullptr;
}

}  // namespace av::font
