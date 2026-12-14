#pragma once
// ArabicVice - Win32 GDI TrueType Arabic Glyph Outline Extractor (GGO_NATIVE | GGO_UNHINTED)
// Extracts exact quadratic Bezier contours, bounding boxes & advance widths for ~185 Arabic glyphs
// (U+060C..U+066A + Presentation Forms-B U+FE70..U+FEFC) normalized to Scaleform 1024-EM space.
#include <array>
#include <cstdint>
#include <string>
#include <vector>

namespace av::font {

enum class PathOpKind : uint8_t {
    MoveTo = 0,
    LineTo = 1,
    QuadTo = 2,
    Close  = 3,
};

struct PathOp {
    PathOpKind kind = PathOpKind::MoveTo;
    float      cx   = 0.0f;  // Control point X (QuadTo only)
    float      cy   = 0.0f;  // Control point Y (QuadTo only)
    float      x    = 0.0f;  // Endpoint X
    float      y    = 0.0f;  // Endpoint Y
};

struct GlyphOutline {
    uint32_t            codepoint   = 0u;
    uint16_t            glyphIndex  = 0u;
    float               advanceX    = 0.0f;
    float               lsb         = 0.0f;
    float               bboxMinX    = 0.0f;
    float               bboxMinY    = 0.0f;
    float               bboxMaxX    = 0.0f;
    float               bboxMaxY    = 0.0f;
    uint32_t            contourCount = 0u;
    std::vector<PathOp> ops;

    bool hasGeometry() const noexcept { return !ops.empty() && contourCount > 0u; }
};

class ArabicGlyphTable {
public:
    static constexpr int kDefaultEmSquare = 1024;

    ArabicGlyphTable();

    // Loads Arabic glyph outlines from an optional private .ttf file (via AddFontResourceExW FR_PRIVATE)
    // and/or a Windows installed font family (falls back to Tahoma -> Segoe UI -> Arial).
    // flipY = true converts GDI Y-up coordinates into Scaleform/GFX Y-down coordinates.
    bool loadFromSystemOrFile(const std::wstring& optionalTtfPath,
                              const std::wstring& familyName,
                              int emSquare = kDefaultEmSquare,
                              bool flipY = true);

    // O(1) lookup for U+0600..U+06FF and U+FE70..U+FEFF (returns nullptr if missing).
    const GlyphOutline* findGlyph(uint32_t cp) const noexcept;

    size_t glyphCount() const noexcept { return glyphs_.size(); }
    size_t nonEmptyCount() const noexcept { return nonEmptyCount_; }
    int    emSquare() const noexcept { return emSquare_; }
    float  ascent() const noexcept { return ascent_; }
    float  descent() const noexcept { return descent_; }
    float  leading() const noexcept { return leading_; }
    const std::wstring& resolvedFamily() const noexcept { return resolvedFamily_; }

    // Builds the standard list of ~185 Arabic codepoints (base + punctuation + digits + Pres Forms-B).
    static std::vector<uint32_t> standardArabicCodepoints();

    // Reads the English/Windows family name (Name ID 1) directly from a TrueType .ttf file if valid.
    static std::wstring readTtfFamilyNameW(const std::wstring& ttfPath);

private:
    static constexpr uint32_t kInvalidIdx = 0xFFFFFFFFu;

    std::vector<GlyphOutline>      glyphs_;
    std::array<uint32_t, 256>      idx0600_{};  // U+0600..U+06FF direct index
    std::array<uint32_t, 144>      idxFE70_{};  // U+FE70..U+FEFF direct index
    size_t                         nonEmptyCount_ = 0;
    int                            emSquare_      = kDefaultEmSquare;
    float                          ascent_        = 0.0f;
    float                          descent_       = 0.0f;
    float                          leading_       = 0.0f;
    std::wstring                   resolvedFamily_;
};

}  // namespace av::font
