// ArabicVice - C++20 Arabic Contextual Shaper, BiDi Visual Reorderer & RAGE Tag Preserver
#include "arabic_shaper.h"

#include <algorithm>
#include <array>
#include <cctype>
#include <cstring>

namespace av::shaper {
namespace {

// ---- Contextual Shaping Forms Table -----------------------------------------------------------
// Each entry maps a base Arabic letter to {isolated, final, initial, medial}.
// Zero in initial/medial indicates a right-joining (or non-joining if final == 0) letter.
struct ArabicForms {
    uint16_t isolated;
    uint16_t finalForm;
    uint16_t initial;
    uint16_t medial;
};

// Direct lookup for U+0621..U+064A (42 entries, index = cp - 0x0621).
constexpr std::array<ArabicForms, 42> kBasicArabicForms = {{
    {0xFE80, 0x0000, 0x0000, 0x0000},  // 0x0621 HAMZA (non-joining)
    {0xFE81, 0xFE82, 0x0000, 0x0000},  // 0x0622 ALEF WITH MADDA ABOVE (right)
    {0xFE83, 0xFE84, 0x0000, 0x0000},  // 0x0623 ALEF WITH HAMZA ABOVE (right)
    {0xFE85, 0xFE86, 0x0000, 0x0000},  // 0x0624 WAW WITH HAMZA ABOVE (right)
    {0xFE87, 0xFE88, 0x0000, 0x0000},  // 0x0625 ALEF WITH HAMZA BELOW (right)
    {0xFE89, 0xFE8A, 0xFE8B, 0xFE8C},  // 0x0626 YEH WITH HAMZA ABOVE (dual)
    {0xFE8D, 0xFE8E, 0x0000, 0x0000},  // 0x0627 ALEF (right)
    {0xFE8F, 0xFE90, 0xFE91, 0xFE92},  // 0x0628 BEH (dual)
    {0xFE93, 0xFE94, 0x0000, 0x0000},  // 0x0629 TEH MARBUTA (right)
    {0xFE95, 0xFE96, 0xFE97, 0xFE98},  // 0x062A TEH (dual)
    {0xFE99, 0xFE9A, 0xFE9B, 0xFE9C},  // 0x062B THEH (dual)
    {0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0},  // 0x062C JEEM (dual)
    {0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4},  // 0x062D HAH (dual)
    {0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8},  // 0x062E KHAH (dual)
    {0xFEA9, 0xFEAA, 0x0000, 0x0000},  // 0x062F DAL (right)
    {0xFEAB, 0xFEAC, 0x0000, 0x0000},  // 0x0630 THAL (right)
    {0xFEAD, 0xFEAE, 0x0000, 0x0000},  // 0x0631 REH (right)
    {0xFEAF, 0xFEB0, 0x0000, 0x0000},  // 0x0632 ZAIN (right)
    {0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4},  // 0x0633 SEEN (dual)
    {0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8},  // 0x0634 SHEEN (dual)
    {0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC},  // 0x0635 SAD (dual)
    {0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0},  // 0x0636 DAD (dual)
    {0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4},  // 0x0637 TAH (dual)
    {0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8},  // 0x0638 ZAH (dual)
    {0xFEC9, 0xFECA, 0xFECB, 0xFECC},  // 0x0639 AIN (dual)
    {0xFECD, 0xFECE, 0xFECF, 0xFED0},  // 0x063A GHAIN (dual)
    {0x0000, 0x0000, 0x0000, 0x0000},  // 0x063B (unused)
    {0x0000, 0x0000, 0x0000, 0x0000},  // 0x063C (unused)
    {0x0000, 0x0000, 0x0000, 0x0000},  // 0x063D (unused)
    {0x0000, 0x0000, 0x0000, 0x0000},  // 0x063E (unused)
    {0x0000, 0x0000, 0x0000, 0x0000},  // 0x063F (unused)
    {0x0640, 0x0640, 0x0640, 0x0640},  // 0x0640 TATWEEL / KASHIDA (join-causing)
    {0xFED1, 0xFED2, 0xFED3, 0xFED4},  // 0x0641 FEH (dual)
    {0xFED5, 0xFED6, 0xFED7, 0xFED8},  // 0x0642 QAF (dual)
    {0xFED9, 0xFEDA, 0xFEDB, 0xFEDC},  // 0x0643 KAF (dual)
    {0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0},  // 0x0644 LAM (dual)
    {0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4},  // 0x0645 MEEM (dual)
    {0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8},  // 0x0646 NOON (dual)
    {0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC},  // 0x0647 HEH (dual)
    {0xFEED, 0xFEEE, 0x0000, 0x0000},  // 0x0648 WAW (right)
    {0xFEEF, 0xFEF0, 0x0000, 0x0000},  // 0x0649 ALEF MAKSURA (right)
    {0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4},  // 0x064A YEH (dual)
}};

bool lookupForms(uint32_t cp, ArabicForms& out) noexcept {
    if (cp >= 0x0621u && cp <= 0x064Au) {
        const ArabicForms f = kBasicArabicForms[cp - 0x0621u];
        if (f.isolated != 0u) {
            out = f;
            return true;
        }
        return false;
    }
    switch (cp) {
        case 0x067Eu: out = {0xFB56, 0xFB57, 0xFB58, 0xFB59}; return true;  // PEH
        case 0x0686u: out = {0xFB7A, 0xFB7B, 0xFB7C, 0xFB7D}; return true;  // TCHEH
        case 0x0698u: out = {0xFB8A, 0xFB8B, 0x0000, 0x0000}; return true;  // JEH
        case 0x06A4u: out = {0xFB6A, 0xFB6B, 0xFB6C, 0xFB6D}; return true;  // VEH
        case 0x06A9u: out = {0xFB8E, 0xFB8F, 0xFB90, 0xFB91}; return true;  // KEHEH
        case 0x06AFu: out = {0xFB92, 0xFB93, 0xFB94, 0xFB95}; return true;  // GAF
        case 0x06BEu: out = {0xFBAA, 0xFBAB, 0xFBAC, 0xFBAD}; return true;  // HEH DOACHASHMEE
        case 0x06CCu: out = {0xFBFC, 0xFBFD, 0xFBFE, 0xFBFF}; return true;  // FARSI YEH
        default:      return false;
    }
}

bool joinsLeft(uint32_t cp) noexcept {
    if (cp == 0x200Du) return true;  // U+200D ZWJ is join-causing (Joining_Type=C)
    ArabicForms f{};
    return lookupForms(cp, f) && f.initial != 0u;
}

bool joinsRight(uint32_t cp) noexcept {
    if (cp == 0x200Du) return true;  // U+200D ZWJ is join-causing (Joining_Type=C)
    ArabicForms f{};
    return lookupForms(cp, f) && f.finalForm != 0u;
}

// Returns isolated & final Presentation Form-B codepoints for Lam + {Alef Madda/HamzaAbove/HamzaBelow/Alef}.
bool lookupLamAlefLigature(uint32_t alefCp, uint16_t& outIsolated, uint16_t& outFinal) noexcept {
    switch (alefCp) {
        case 0x0622u: outIsolated = 0xFEF5u; outFinal = 0xFEF6u; return true;  // لآ
        case 0x0623u: outIsolated = 0xFEF7u; outFinal = 0xFEF8u; return true;  // لأ
        case 0x0625u: outIsolated = 0xFEF9u; outFinal = 0xFEFAu; return true;  // لإ
        case 0x0627u: outIsolated = 0xFEFBu; outFinal = 0xFEFCu; return true;  // لا
        default:      return false;
    }
}

bool isArabicCodepoint(uint32_t cp) noexcept {
    return (cp >= 0x0600u && cp <= 0x06FFu) ||
           (cp >= 0x0750u && cp <= 0x077Fu) ||
           (cp >= 0x08A0u && cp <= 0x08FFu) ||
           (cp >= 0xFB50u && cp <= 0xFDFFu) ||
           (cp >= 0xFE70u && cp <= 0xFEFFu);
}

// ---- RAGE & Inline HTML Tag Tokenizer ---------------------------------------------------------
constexpr size_t kMaxTagBody = 200;
constexpr size_t kMaxRageTildeBody = 160;  // Real GTA VI 1.0.2.1 multi-axis prompts reach 112+ chars

inline bool isRageTildeBodyChar(char c) noexcept {
    const uint8_t u = static_cast<uint8_t>(c);
    if (u >= 0x80u) return false;
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') ||
           c == '_' || c == ':' || c == '-' || c == '.' || c == '/' || c == '+' || c == '#' ||
           c == '$' || c == '|' || c == '=' || c == ',';
}

inline char lowerAscii(char c) noexcept {
    return (c >= 'A' && c <= 'Z') ? static_cast<char>(c - 'A' + 'a') : c;
}

inline bool equalsNoCase(std::string_view a, std::string_view lower) noexcept {
    if (a.size() != lower.size()) return false;
    for (size_t i = 0; i < a.size(); ++i) {
        if (lowerAscii(a[i]) != lower[i]) return false;
    }
    return true;
}

inline bool startsWithNoCase(std::string_view a, std::string_view lowerPrefix) noexcept {
    if (a.size() < lowerPrefix.size()) return false;
    for (size_t i = 0; i < lowerPrefix.size(); ++i) {
        if (lowerAscii(a[i]) != lowerPrefix[i]) return false;
    }
    return true;
}

inline bool hasKnownRageSpacePrefix(std::string_view body) noexcept {
    return startsWithNoCase(body, "blip_") ||
           startsWithNoCase(body, "input_") ||
           startsWithNoCase(body, "hud_") ||
           startsWithNoCase(body, "color_");
}

// Matches a well-formed ~...~ RAGE 9 tag at s[i] == '~'. Returns total length including both '~', or 0.
// Supports $ | = , (e.g. ~1$~, ~BLIP_OBJECTIVE|COLOR_MISSION_STORY~, ~INPUT_ATTACK|PromptId=CTX_SWING,Gutter~)
// and a single trailing space before '~' ONLY for known RAGE prefixes (e.g. ~BLIP_EMOJI_SWEAT ~).
// Rejects prose tildes like "حوالي ~50 متر و ~100 متر", empty "~~", unclosed tags, and >160-char bodies.
size_t matchRageTildeTag(std::string_view s, size_t i) noexcept {
    if (i >= s.size() || s[i] != '~') return 0;
    const size_t first = i + 1;
    const size_t limit = (s.size() - first > kMaxRageTildeBody + 1) ? (first + kMaxRageTildeBody + 1) : s.size();
    for (size_t j = first; j < limit; ++j) {
        const char c = s[j];
        if (c == '~') {
            const size_t bodyLen = j - first;
            return (bodyLen > 0) ? (bodyLen + 2) : 0;
        }
        if (c == ' ') {
            if (j + 1 < limit && s[j + 1] == '~') {
                const std::string_view prefixBody = s.substr(first, j - first);
                if (hasKnownRageSpacePrefix(prefixBody)) {
                    return (j + 1 - first) + 2;
                }
            }
            return 0;
        }
        if (!isRageTildeBodyChar(c)) return 0;
    }
    return 0;
}

// Matches known Scaleform HTML formatting tags (<FONT ...>, </FONT>, <C>, </C>, <B>, </B>, <I>, </I>, <br>, <br/>).
size_t matchHtmlTag(std::string_view s, size_t i, bool& outIsBreak) noexcept {
    outIsBreak = false;
    if (i >= s.size() || s[i] != '<') return 0;
    size_t end = std::string_view::npos;
    for (size_t k = i + 1; k < s.size() && (k - i) <= kMaxTagBody + 1; ++k) {
        const char c = s[k];
        if (c == '>') {
            end = k;
            break;
        }
        if (c == '<' || c == '\n' || c == '\r') return 0;
    }
    if (end == std::string_view::npos) return 0;
    std::string_view body = s.substr(i + 1, end - i - 1);
    while (!body.empty() && body.back() == ' ') body.remove_suffix(1);
    const size_t len = end - i + 1;
    if (equalsNoCase(body, "br") || equalsNoCase(body, "br/") || equalsNoCase(body, "br /")) {
        outIsBreak = true;
        return len;
    }
    if (equalsNoCase(body, "/font") || equalsNoCase(body, "c") || equalsNoCase(body, "/c") ||
        equalsNoCase(body, "b") || equalsNoCase(body, "/b") || equalsNoCase(body, "i") || equalsNoCase(body, "/i")) {
        return len;
    }
    if (startsWithNoCase(body, "font") && (body.size() == 4 || body[4] == ' ')) {
        return len;
    }
    return 0;
}

bool isRageColorResetTag(std::string_view body) noexcept {
    return equalsNoCase(body, "s");
}

bool isRageHighlightTag(std::string_view body) noexcept {
    return equalsNoCase(body, "h");
}

// Color state tags that color subsequent text until ~s~ or another color tag.
// (~h~ highlight/bold is tracked separately so ~r~~h~...~s~ preserves both color and highlight.)
// Note: ~t~ is a RAGE speech metadata tag stripped by SpeechParse (NOT a color tag!).
bool isRageColorStateTag(std::string_view body) noexcept {
    if (body.size() == 1) {
        const char c = lowerAscii(body[0]);
        switch (c) {
            case 'r': case 'g': case 'b': case 'y': case 'p': case 'q':
            case 'o': case 'c': case 'm': case 'u': case 'w':
            case 'd': case 'f': case 'l': case 'v':
                return true;
            default:
                return false;
        }
    }
    return startsWithNoCase(body, "hc_") || startsWithNoCase(body, "hud_colour_") ||
           startsWithNoCase(body, "color_") || startsWithNoCase(body, "colour_");
}

// Speech chunk split tags processed by GTA VI SpeechParse1/2/3 BEFORE CSubtitleItem::ctor:
//   ~sl:...~ splits timed dialogue chunks (SpeechParse2 drops anything before the first ~sl:!),
//   ~lr:...~ is rewritten by SpeechParse (@ 0x02A91C45) to "~rp~~sl:..." before splitting,
//   ~rp~ splits/filters repeated dialogue chunks.
bool isRageSpeechSplitTag(std::string_view body) noexcept {
    return startsWithNoCase(body, "sl:") ||
           startsWithNoCase(body, "lr:") ||
           equalsNoCase(body, "rp");
}

// Hard structural chunk/line boundaries that MUST stay in exact logical position and NEVER
// participate in VisualRtl reordering or cross-chunk word wrapping:
//   ~n~ / ~N~ (line break), ~sl:...~ / ~lr:...~ (timed speech split), ~rp~ (speech split),
//   ~t~ / ~z~ (stripped speech metadata markers).
bool isRageHardBoundaryTag(std::string_view body) noexcept {
    return equalsNoCase(body, "n") ||
           isRageSpeechSplitTag(body) ||
           equalsNoCase(body, "t") ||
           equalsNoCase(body, "z");
}

// ---- Segment & BiDi Core Types ----------------------------------------------------------------
struct ActiveStyle {
    std::string rageColor;     // e.g. "~r~" or "~HC_0xFF0000~" or empty
    std::string htmlFont;      // e.g. "<FONT size='20'>" or empty
    bool        rageHighlight = false;  // ~h~ highlight/bold modifier (reset by ~s~)
    bool        bold   = false;
    bool        italic = false;
    bool        caps   = false;

    bool operator==(const ActiveStyle& o) const noexcept {
        return rageColor == o.rageColor && htmlFont == o.htmlFont &&
               rageHighlight == o.rageHighlight &&
               bold == o.bold && italic == o.italic && caps == o.caps;
    }
};

enum class BidiClass : uint8_t {
    R  = 0,  // Strong RTL (Arabic letters, Presentation Forms, Hebrew)
    L  = 1,  // Strong LTR (Latin, inline RAGE icons/placeholders like ~INPUT_...~, ~1~)
    EN = 2,  // European / Arabic-Indic number digits
    ET = 3,  // Number terminator ($, %, +, -)
    CS = 4,  // Common separator (,, ., :)
    N  = 5,  // Neutral (whitespace, punctuation, brackets)
};

BidiClass classifyCodepoint(uint32_t cp) noexcept {
    if (cp >= '0' && cp <= '9') return BidiClass::EN;
    if (cp >= 0x0660u && cp <= 0x0669u) return BidiClass::EN;  // Arabic-Indic digits
    if (cp >= 0x06F0u && cp <= 0x06F9u) return BidiClass::EN;  // Extended Arabic-Indic digits
    if ((cp >= 'A' && cp <= 'Z') || (cp >= 'a' && cp <= 'z') ||
        (cp >= 0x00C0u && cp <= 0x024Fu)) {
        return BidiClass::L;
    }
    if (cp == '$' || cp == '%' || cp == '+' || cp == '-' || cp == 0x20ACu || cp == 0x00A3u) {
        return BidiClass::ET;
    }
    if (cp == ',' || cp == '.' || cp == ':' || cp == '/') {
        return BidiClass::CS;
    }
    if ((cp >= 0x0600u && cp <= 0x06FFu) ||
        (cp >= 0x0750u && cp <= 0x077Fu) ||
        (cp >= 0x08A0u && cp <= 0x08FFu) ||
        (cp >= 0xFB50u && cp <= 0xFDFFu) ||
        (cp >= 0xFE70u && cp <= 0xFEFFu) ||
        (cp >= 0x0590u && cp <= 0x05FFu)) {
        // Arabic comma/semicolon/question mark are RTL-biased neutrals (stay clean in RTL flow)
        if (cp == 0x060Cu || cp == 0x061Bu || cp == 0x061Fu) return BidiClass::R;
        return BidiClass::R;
    }
    return BidiClass::N;
}

// An indivisible visual cluster: either an opaque inline RAGE tag (e.g. ~INPUT_CONTEXT~) or
// a base codepoint + any trailing combining diacritics, carrying its active style.
struct VisualAtom {
    bool                  isOpaqueTag = false;
    std::string           opaqueBytes;       // Set when isOpaqueTag == true
    uint32_t              baseCp = 0u;       // Base codepoint (shaped Presentation Form-B for Arabic)
    std::vector<uint32_t> marks;             // Combining diacritics attached to baseCp
    BidiClass             cls = BidiClass::N;
    uint8_t               level = 0u;        // Resolved BiDi embedding level (1 = RTL, 2 = LTR)
    ActiveStyle           style;
};

// Contextual Arabic shaping on a sequence of UTF-32 codepoints (no tags inside).
// Produces shaped codepoints, optional logical indices, and optional absorbed Alef indices (-1 if none).
void shapeCodepointRun(const std::vector<uint32_t>& in,
                       bool stripDiacritics,
                       std::vector<uint32_t>& outCps,
                       std::vector<uint32_t>* outSrcIndices = nullptr,
                       std::vector<int32_t>* outAbsorbedIdx = nullptr) {
    const size_t n = in.size();
    outCps.clear();
    outCps.reserve(n);
    if (outSrcIndices) {
        outSrcIndices->clear();
        outSrcIndices->reserve(n);
    }
    if (outAbsorbedIdx) {
        outAbsorbedIdx->clear();
        outAbsorbedIdx->reserve(n);
    }

    auto findPrevBase = [&](size_t idx) -> int64_t {
        for (int64_t j = static_cast<int64_t>(idx) - 1; j >= 0; --j) {
            if (!isArabicTransparent(in[static_cast<size_t>(j)])) return j;
        }
        return -1;
    };
    auto findNextBase = [&](size_t idx) -> int64_t {
        for (size_t j = idx + 1; j < n; ++j) {
            if (!isArabicTransparent(in[j])) return static_cast<int64_t>(j);
        }
        return -1;
    };

    for (size_t i = 0; i < n; ++i) {
        const uint32_t cp = in[i];
        if (isArabicDiacritic(cp)) {
            if (!stripDiacritics) {
                outCps.push_back(cp);
                if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(i));
                if (outAbsorbedIdx) outAbsorbedIdx->push_back(-1);
            }
            continue;
        }

        // Check mandatory Lam + Alef ligatures (even if diacritics sit between Lam and Alef).
        if (cp == 0x0644u) {
            const int64_t nextIdx = findNextBase(i);
            if (nextIdx >= 0) {
                uint16_t ligIso = 0u, ligFin = 0u;
                if (lookupLamAlefLigature(in[static_cast<size_t>(nextIdx)], ligIso, ligFin)) {
                    const int64_t prevIdx = findPrevBase(i);
                    const bool prevJoins = (prevIdx >= 0) && joinsLeft(in[static_cast<size_t>(prevIdx)]);
                    outCps.push_back(prevJoins ? ligFin : ligIso);
                    if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(i));
                    if (outAbsorbedIdx) outAbsorbedIdx->push_back(static_cast<int32_t>(nextIdx));

                    // Preserve any intervening diacritics after the merged ligature (unless stripping).
                    if (!stripDiacritics) {
                        for (size_t k = i + 1; k < static_cast<size_t>(nextIdx); ++k) {
                            outCps.push_back(in[k]);
                            if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(k));
                            if (outAbsorbedIdx) outAbsorbedIdx->push_back(-1);
                        }
                    }
                    i = static_cast<size_t>(nextIdx);
                    continue;
                }
            }
        }

        ArabicForms forms{};
        if (lookupForms(cp, forms)) {
            if (cp == 0x0640u) {
                outCps.push_back(cp);
                if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(i));
                if (outAbsorbedIdx) outAbsorbedIdx->push_back(-1);
                continue;
            }
            const int64_t prevIdx = findPrevBase(i);
            const int64_t nextIdx = findNextBase(i);
            const bool prevJoins = (prevIdx >= 0) && joinsLeft(in[static_cast<size_t>(prevIdx)]);
            const bool nextJoins = (nextIdx >= 0) && joinsRight(in[static_cast<size_t>(nextIdx)]);

            uint32_t shaped = forms.isolated;
            if (prevJoins && nextJoins && forms.medial != 0u) {
                shaped = forms.medial;
            } else if (prevJoins && forms.finalForm != 0u) {
                shaped = forms.finalForm;
            } else if (nextJoins && forms.initial != 0u) {
                shaped = forms.initial;
            }
            outCps.push_back(shaped);
            if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(i));
            if (outAbsorbedIdx) outAbsorbedIdx->push_back(-1);
        } else {
            outCps.push_back(cp);
            if (outSrcIndices) outSrcIndices->push_back(static_cast<uint32_t>(i));
            if (outAbsorbedIdx) outAbsorbedIdx->push_back(-1);
        }
    }
}

uint32_t matchingCloseBracket(uint32_t openCp) noexcept {
    switch (openCp) {
        case '(':     return ')';
        case '[':     return ']';
        case '{':     return '}';
        case 0x00ABu: return 0x00BBu;
        default:      return 0u;
    }
}

bool isCloseBracket(uint32_t cp) noexcept {
    return cp == ')' || cp == ']' || cp == '}' || cp == 0x00BBu;
}

// Resolve BiDi levels on a single visual line of atoms (base RTL = 1, embedded LTR/numbers = 2).
void resolveBidiLevelsRtl(std::vector<VisualAtom>& atoms) {
    const size_t n = atoms.size();
    if (n == 0) return;

    // Work on a mutable class array following UAX #9 weak/neutral rules for RTL paragraphs.
    std::vector<BidiClass> cls(n);
    for (size_t i = 0; i < n; ++i) cls[i] = atoms[i].cls;

    // 1. Weak number separators/terminators: attach CS (.,:/,) between two EN, and ET ($%+-) adjacent to EN.
    for (size_t i = 0; i < n; ++i) {
        if (cls[i] == BidiClass::CS) {
            const bool leftEn  = (i > 0 && cls[i - 1] == BidiClass::EN);
            const bool rightEn = (i + 1 < n && cls[i + 1] == BidiClass::EN);
            if (leftEn && rightEn) {
                cls[i] = BidiClass::EN;
            } else {
                cls[i] = BidiClass::N;
            }
        }
    }
    // Propagate ET adjacent to EN (handles both "$1,250" and "100%" and "-50").
    for (size_t i = 0; i < n; ++i) {
        if (cls[i] != BidiClass::ET) continue;
        size_t j = i;
        while (j < n && cls[j] == BidiClass::ET) ++j;
        const bool leftEn  = (i > 0 && cls[i - 1] == BidiClass::EN);
        const bool rightEn = (j < n && cls[j] == BidiClass::EN);
        const BidiClass next = (leftEn || rightEn) ? BidiClass::EN : BidiClass::N;
        for (size_t k = i; k < j; ++k) cls[k] = next;
        i = j - 1;
    }

    // 1.5 Lightweight UAX #9 N0 paired-bracket resolution (base embedding direction = R).
    // Keeps LTR parenthesized tokens like "GTA (6)" unmirrored inside an RTL paragraph while
    // mirroring RTL-contextual brackets like "تأكيد (100%)".
    struct OpenSlot {
        size_t   idx = 0;
        uint32_t expectedClose = 0u;
    };
    struct BracketPair {
        size_t openIdx = 0;
        size_t closeIdx = 0;
    };
    std::array<OpenSlot, 64> stack{};
    size_t stackTop = 0;
    std::vector<BracketPair> pairs;
    for (size_t i = 0; i < n; ++i) {
        if (atoms[i].isOpaqueTag || cls[i] != BidiClass::N) continue;
        const uint32_t cp = atoms[i].baseCp;
        const uint32_t closeCp = matchingCloseBracket(cp);
        if (closeCp != 0u) {
            if (stackTop < stack.size()) {
                stack[stackTop++] = OpenSlot{i, closeCp};
            }
        } else if (isCloseBracket(cp)) {
            for (size_t s = stackTop; s > 0; --s) {
                if (stack[s - 1].expectedClose == cp) {
                    pairs.push_back(BracketPair{stack[s - 1].idx, i});
                    stackTop = s - 1;
                    break;
                }
            }
        }
    }
    if (pairs.size() > 1) {
        std::sort(pairs.begin(), pairs.end(),
                  [](const BracketPair& a, const BracketPair& b) { return a.openIdx < b.openIdx; });
    }
    for (const BracketPair& p : pairs) {
        bool hasStrongBase = false;  // R
        bool hasStrongOpp  = false;  // L or EN
        for (size_t k = p.openIdx + 1; k < p.closeIdx; ++k) {
            if (cls[k] == BidiClass::R) {
                hasStrongBase = true;
                break;
            }
            if (cls[k] == BidiClass::L || cls[k] == BidiClass::EN) {
                hasStrongOpp = true;
            }
        }
        if (hasStrongBase) {
            cls[p.openIdx] = BidiClass::R;
            cls[p.closeIdx] = BidiClass::R;
        } else if (hasStrongOpp) {
            BidiClass prevStrong = BidiClass::R;
            for (size_t k = p.openIdx; k > 0; --k) {
                const BidiClass c = cls[k - 1];
                if (c == BidiClass::R) {
                    prevStrong = BidiClass::R;
                    break;
                }
                if (c == BidiClass::L || c == BidiClass::EN) {
                    prevStrong = BidiClass::L;
                    break;
                }
            }
            cls[p.openIdx] = prevStrong;
            cls[p.closeIdx] = prevStrong;
        }
    }

    // 2. Neutral resolution (N between two L/EN -> L; otherwise base RTL -> R).
    auto strongDir = [](BidiClass c) -> BidiClass {
        return (c == BidiClass::L || c == BidiClass::EN) ? BidiClass::L : BidiClass::R;
    };
    for (size_t i = 0; i < n; ++i) {
        if (cls[i] != BidiClass::N) continue;
        size_t j = i;
        while (j < n && cls[j] == BidiClass::N) ++j;

        // Keep spaces/punctuation between two L/EN spans inside the LTR span (e.g. "Vice City", "GTA (6)").
        const BidiClass prevStrong = (i > 0) ? strongDir(cls[i - 1]) : BidiClass::R;
        const BidiClass nextStrong = (j < n) ? strongDir(cls[j])     : BidiClass::R;
        const BidiClass resolved = (prevStrong == BidiClass::L && nextStrong == BidiClass::L)
                                       ? BidiClass::L
                                       : BidiClass::R;
        for (size_t k = i; k < j; ++k) cls[k] = resolved;
        i = j - 1;
    }

    // 3. Assign levels: R -> 1 (RTL), L / EN -> 2 (LTR embedded inside RTL).
    for (size_t i = 0; i < n; ++i) {
        atoms[i].level = (cls[i] == BidiClass::L || cls[i] == BidiClass::EN) ? 2u : 1u;
    }
}

// Reorder atoms visually according to levels (1 = RTL, 2 = LTR) and mirror brackets at level 1.
void reorderVisualRtl(std::vector<VisualAtom>& atoms) {
    if (atoms.empty()) return;
    // Mirror paired brackets belonging to RTL level 1.
    for (VisualAtom& a : atoms) {
        if (!a.isOpaqueTag && (a.level & 1u) != 0u) {
            a.baseCp = mirrorBracket(a.baseCp);
        }
    }
    // UAX #9 L2: reverse contiguous runs of level >= 2, then reverse entire level >= 1 line!
    // Reversing level-2 runs first, then reversing the whole line places level-2 runs in
    // forward visual order inside the right-to-left line!
    const size_t n = atoms.size();
    size_t i = 0;
    while (i < n) {
        if (atoms[i].level >= 2u) {
            size_t j = i + 1;
            while (j < n && atoms[j].level >= 2u) ++j;
            std::reverse(atoms.begin() + static_cast<ptrdiff_t>(i),
                         atoms.begin() + static_cast<ptrdiff_t>(j));
            i = j;
        } else {
            ++i;
        }
    }
    std::reverse(atoms.begin(), atoms.end());
}

void emitStyleTransition(std::string& out, const ActiveStyle& cur, const ActiveStyle& next) {
    if (cur == next) return;
    // Close HTML inline styles that turned off or changed
    if (cur.italic && !next.italic) out += "</I>";
    if (cur.bold && !next.bold)     out += "</B>";
    if (cur.caps && !next.caps)     out += "</C>";
    if (!cur.htmlFont.empty() && cur.htmlFont != next.htmlFont) out += "</FONT>";

    // Update RAGE color and ~h~ highlight flags (~s~ resets both).
    const bool colorChanged = (cur.rageColor != next.rageColor);
    const bool hiOff = (cur.rageHighlight && !next.rageHighlight);
    const bool hiOn  = (!cur.rageHighlight && next.rageHighlight);
    if (colorChanged || hiOff) {
        if (next.rageColor.empty() || hiOff) {
            if (!cur.rageColor.empty() || cur.rageHighlight) {
                out += "~s~";
            }
            if (!next.rageColor.empty()) {
                out += next.rageColor;
            }
            if (next.rageHighlight) {
                out += "~h~";
            }
        } else {
            out += next.rageColor;
            if (hiOn) {
                out += "~h~";
            }
        }
    } else if (hiOn) {
        out += "~h~";
    }

    // Open HTML inline styles that turned on or changed
    if (!next.htmlFont.empty() && cur.htmlFont != next.htmlFont) out += next.htmlFont;
    if (!cur.caps && next.caps)     out += "<C>";
    if (!cur.bold && next.bold)     out += "<B>";
    if (!cur.italic && next.italic) out += "<I>";
}

// Process a single line (no line-break tokens inside) in VisualRtl mode.
std::string processLineVisual(std::string_view line, bool stripDiacritics, ActiveStyle& styleCarry) {
    if (line.empty()) return {};

    // Fast path: if line contains no Arabic at all, still update styleCarry accurately and return verbatim!
    const bool hasAr = containsArabic(line);
    const ActiveStyle entryStyle = styleCarry;

    struct Piece {
        bool        isTag = false;
        std::string text;
        ActiveStyle style;
    };

    std::vector<Piece> pieces;
    ActiveStyle cur = styleCarry;
    size_t i = 0;
    size_t textStart = 0;

    auto flushText = [&](size_t endPos) {
        if (endPos > textStart) {
            pieces.push_back(Piece{false, std::string(line.substr(textStart, endPos - textStart)), cur});
        }
    };

    while (i < line.size()) {
        if (line[i] == '~') {
            const size_t tlen = matchRageTildeTag(line, i);
            if (tlen > 0) {
                flushText(i);
                const std::string_view full = line.substr(i, tlen);
                const std::string_view body = line.substr(i + 1, tlen - 2);
                if (isRageColorResetTag(body)) {
                    cur.rageColor.clear();
                    cur.rageHighlight = false;
                } else if (isRageHighlightTag(body)) {
                    cur.rageHighlight = true;
                } else if (isRageColorStateTag(body)) {
                    cur.rageColor.assign(full);
                } else {
                    // Inline opaque tag (~INPUT_...~, ~1~, ~a~, ~BLIP_...~, etc.)
                    pieces.push_back(Piece{true, std::string(full), cur});
                }
                i += tlen;
                textStart = i;
                continue;
            }
        } else if (line[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(line, i, isBr);
            if (hlen > 0 && !isBr) {
                flushText(i);
                const std::string_view full = line.substr(i, hlen);
                std::string_view body = line.substr(i + 1, hlen - 2);
                while (!body.empty() && body.back() == ' ') body.remove_suffix(1);
                if (equalsNoCase(body, "b"))        cur.bold = true;
                else if (equalsNoCase(body, "/b"))  cur.bold = false;
                else if (equalsNoCase(body, "i"))   cur.italic = true;
                else if (equalsNoCase(body, "/i"))  cur.italic = false;
                else if (equalsNoCase(body, "c"))   cur.caps = true;
                else if (equalsNoCase(body, "/c"))  cur.caps = false;
                else if (equalsNoCase(body, "/font")) cur.htmlFont.clear();
                else if (startsWithNoCase(body, "font")) cur.htmlFont.assign(full);
                i += hlen;
                textStart = i;
                continue;
            }
        }
        ++i;
    }
    flushText(line.size());
    styleCarry = cur;

    if (!hasAr) {
        return std::string(line);
    }

    // Build styled visual atoms: shape each text piece's Arabic codepoints, group combining marks with base.
    std::vector<VisualAtom> atoms;
    atoms.reserve(line.size());

    for (const Piece& p : pieces) {
        if (p.isTag) {
            VisualAtom a;
            a.isOpaqueTag = true;
            a.opaqueBytes = p.text;
            a.cls = BidiClass::L;  // Inline button/placeholder token behaves like an LTR icon
            a.style = p.style;
            atoms.push_back(std::move(a));
            continue;
        }
        const std::vector<uint32_t> rawCps = utf8ToUtf32(p.text);
        std::vector<uint32_t> shaped;
        shapeCodepointRun(rawCps, stripDiacritics, shaped, nullptr);
        for (uint32_t cp : shaped) {
            if (isArabicDiacritic(cp)) {
                if (!atoms.empty() && !atoms.back().isOpaqueTag) {
                    atoms.back().marks.push_back(cp);
                }
                continue;
            }
            VisualAtom a;
            a.baseCp = cp;
            a.cls = classifyCodepoint(cp);
            a.style = p.style;
            atoms.push_back(std::move(a));
        }
    }

    resolveBidiLevelsRtl(atoms);
    reorderVisualRtl(atoms);

    // Serialize visually reordered atoms with minimal style transitions!
    std::string out;
    out.reserve(line.size() + 32);
    ActiveStyle emitted = entryStyle;
    for (const VisualAtom& a : atoms) {
        emitStyleTransition(out, emitted, a.style);
        emitted = a.style;
        if (a.isOpaqueTag) {
            out += a.opaqueBytes;
        } else {
            appendUtf8(out, a.baseCp);
            for (uint32_t m : a.marks) appendUtf8(out, m);
        }
    }
    emitStyleTransition(out, emitted, styleCarry);
    return out;
}

}  // namespace

// ---- Public UTF-8 / UTF-32 Codec --------------------------------------------------------------
std::vector<uint32_t> utf8ToUtf32(std::string_view utf8) {
    std::vector<uint32_t> out;
    out.reserve(utf8.size());
    const size_t n = utf8.size();
    size_t i = 0;
    while (i < n) {
        const uint8_t b0 = static_cast<uint8_t>(utf8[i]);
        if (b0 < 0x80u) {
            out.push_back(b0);
            ++i;
        } else if ((b0 & 0xE0u) == 0xC0u) {
            if (i + 1 < n) {
                const uint8_t b1 = static_cast<uint8_t>(utf8[i + 1]);
                if ((b1 & 0xC0u) == 0x80u) {
                    const uint32_t cp = (static_cast<uint32_t>(b0 & 0x1Fu) << 6) |
                                        static_cast<uint32_t>(b1 & 0x3Fu);
                    if (cp >= 0x80u) out.push_back(cp);
                    i += 2;
                    continue;
                }
            }
            ++i;  // Skip malformed lead byte safely
        } else if ((b0 & 0xF0u) == 0xE0u) {
            if (i + 2 < n) {
                const uint8_t b1 = static_cast<uint8_t>(utf8[i + 1]);
                const uint8_t b2 = static_cast<uint8_t>(utf8[i + 2]);
                if ((b1 & 0xC0u) == 0x80u && (b2 & 0xC0u) == 0x80u) {
                    const uint32_t cp = (static_cast<uint32_t>(b0 & 0x0Fu) << 12) |
                                        (static_cast<uint32_t>(b1 & 0x3Fu) << 6) |
                                        static_cast<uint32_t>(b2 & 0x3Fu);
                    if (cp >= 0x800u && !(cp >= 0xD800u && cp <= 0xDFFFu)) {
                        out.push_back(cp);
                    }
                    i += 3;
                    continue;
                }
            }
            ++i;
        } else if ((b0 & 0xF8u) == 0xF0u) {
            if (i + 3 < n) {
                const uint8_t b1 = static_cast<uint8_t>(utf8[i + 1]);
                const uint8_t b2 = static_cast<uint8_t>(utf8[i + 2]);
                const uint8_t b3 = static_cast<uint8_t>(utf8[i + 3]);
                if ((b1 & 0xC0u) == 0x80u && (b2 & 0xC0u) == 0x80u && (b3 & 0xC0u) == 0x80u) {
                    const uint32_t cp = (static_cast<uint32_t>(b0 & 0x07u) << 18) |
                                        (static_cast<uint32_t>(b1 & 0x3Fu) << 12) |
                                        (static_cast<uint32_t>(b2 & 0x3Fu) << 6) |
                                        static_cast<uint32_t>(b3 & 0x3Fu);
                    if (cp >= 0x10000u && cp <= 0x10FFFFu) {
                        out.push_back(cp);
                    }
                    i += 4;
                    continue;
                }
            }
            ++i;
        } else {
            ++i;  // Stray continuation or >= 0xF8 byte
        }
    }
    return out;
}

void appendUtf8(std::string& out, uint32_t cp) {
    if (cp < 0x80u) {
        out.push_back(static_cast<char>(cp));
    } else if (cp < 0x800u) {
        out.push_back(static_cast<char>(0xC0u | (cp >> 6)));
        out.push_back(static_cast<char>(0x80u | (cp & 0x3Fu)));
    } else if (cp < 0x10000u) {
        if (cp >= 0xD800u && cp <= 0xDFFFu) return;
        out.push_back(static_cast<char>(0xE0u | (cp >> 12)));
        out.push_back(static_cast<char>(0x80u | ((cp >> 6) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | (cp & 0x3Fu)));
    } else if (cp <= 0x10FFFFu) {
        out.push_back(static_cast<char>(0xF0u | (cp >> 18)));
        out.push_back(static_cast<char>(0x80u | ((cp >> 12) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | ((cp >> 6) & 0x3Fu)));
        out.push_back(static_cast<char>(0x80u | (cp & 0x3Fu)));
    }
}

std::string utf32ToUtf8(const std::vector<uint32_t>& cps) {
    std::string out;
    out.reserve(cps.size() * 2);
    for (uint32_t cp : cps) appendUtf8(out, cp);
    return out;
}

bool containsArabic(std::string_view utf8) noexcept {
    const size_t n = utf8.size();
    for (size_t i = 0; i < n; ++i) {
        const uint8_t b0 = static_cast<uint8_t>(utf8[i]);
        if (b0 < 0x80u) continue;
        // 2-byte UTF-8: U+0600..U+077F starts with 0xD8..0xDD
        if (b0 >= 0xD8u && b0 <= 0xDDu && i + 1 < n) {
            const uint8_t b1 = static_cast<uint8_t>(utf8[i + 1]);
            if ((b1 & 0xC0u) == 0x80u) {
                const uint32_t cp = (static_cast<uint32_t>(b0 & 0x1Fu) << 6) |
                                    static_cast<uint32_t>(b1 & 0x3Fu);
                if (isArabicCodepoint(cp)) return true;
            }
        }
        // 3-byte UTF-8: U+08A0..U+08FF (0xE0) and U+FB50..U+FEFF (0xEF)
        if ((b0 == 0xE0u || b0 == 0xEFu) && i + 2 < n) {
            const uint8_t b1 = static_cast<uint8_t>(utf8[i + 1]);
            const uint8_t b2 = static_cast<uint8_t>(utf8[i + 2]);
            if ((b1 & 0xC0u) == 0x80u && (b2 & 0xC0u) == 0x80u) {
                const uint32_t cp = (static_cast<uint32_t>(b0 & 0x0Fu) << 12) |
                                    (static_cast<uint32_t>(b1 & 0x3Fu) << 6) |
                                    static_cast<uint32_t>(b2 & 0x3Fu);
                if (isArabicCodepoint(cp)) return true;
            }
        }
    }
    return false;
}

bool isArabicLetter(uint32_t cp) noexcept {
    ArabicForms f{};
    return lookupForms(cp, f);
}

bool isArabicDiacritic(uint32_t cp) noexcept {
    return (cp >= 0x064Bu && cp <= 0x065Fu) || cp == 0x0670u ||
           (cp >= 0x06D6u && cp <= 0x06EDu);
}

bool isArabicTransparent(uint32_t cp) noexcept {
    // Only combining diacritics are transparent; U+0640 tatweel and U+200D ZWJ are join-causing.
    return isArabicDiacritic(cp);
}

uint32_t mirrorBracket(uint32_t cp) noexcept {
    switch (cp) {
        case '(':     return ')';
        case ')':     return '(';
        case '[':     return ']';
        case ']':     return '[';
        case '{':     return '}';
        case '}':     return '{';
        case '<':     return '>';
        case '>':     return '<';
        case 0x00ABu: return 0x00BBu;  // « -> »
        case 0x00BBu: return 0x00ABu;  // » -> «
        default:      return cp;
    }
}

// ---- Mode 1: Logical-Order Contextual Shaping (Tag-Safe) --------------------------------------
std::string shapeLogicalUtf8(std::string_view utf8, bool stripDiacritics) {
    if (utf8.empty() || !containsArabic(utf8)) return std::string(utf8);

    std::string out;
    out.reserve(utf8.size() + 16);
    size_t i = 0;
    size_t textStart = 0;

    auto flushText = [&](size_t endPos) {
        if (endPos <= textStart) return;
        const std::string_view seg = utf8.substr(textStart, endPos - textStart);
        if (!containsArabic(seg)) {
            out.append(seg);
            return;
        }
        const std::vector<uint32_t> raw = utf8ToUtf32(seg);
        std::vector<uint32_t> shaped;
        shapeCodepointRun(raw, stripDiacritics, shaped, nullptr);
        out += utf32ToUtf8(shaped);
    };

    while (i < utf8.size()) {
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0) {
                flushText(i);
                out.append(utf8.substr(i, tlen));
                i += tlen;
                textStart = i;
                continue;
            }
        } else if (utf8[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0) {
                flushText(i);
                out.append(utf8.substr(i, hlen));
                i += hlen;
                textStart = i;
                continue;
            }
        }
        ++i;
    }
    flushText(utf8.size());
    return out;
}

// ---- Mode 2: Visual RTL Shaping + Per-Line BiDi + RAGE Tag Preservation -----------------------
std::string shapeVisualRtlUtf8(std::string_view utf8, bool stripDiacritics) {
    if (utf8.empty() || !containsArabic(utf8)) return std::string(utf8);

    std::string out;
    out.reserve(utf8.size() + 32);
    ActiveStyle styleCarry{};
    size_t lineStart = 0;
    size_t i = 0;

    while (i < utf8.size()) {
        if (utf8[i] == '\n') {
            out += processLineVisual(utf8.substr(lineStart, i - lineStart), stripDiacritics, styleCarry);
            out.push_back('\n');
            ++i;
            lineStart = i;
            continue;
        }
        if (utf8[i] == '\r' && i + 1 < utf8.size() && utf8[i + 1] == '\n') {
            out += processLineVisual(utf8.substr(lineStart, i - lineStart), stripDiacritics, styleCarry);
            out += "\r\n";
            i += 2;
            lineStart = i;
            continue;
        }
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0) {
                const std::string_view body = utf8.substr(i + 1, tlen - 2);
                if (isRageHardBoundaryTag(body)) {
                    out += processLineVisual(utf8.substr(lineStart, i - lineStart), stripDiacritics, styleCarry);
                    if (isRageSpeechSplitTag(body)) {
                        // Each ~sl:...~ / ~lr:...~ / ~rp~ chunk is parsed into a separate subtitle item; do not bleed styles.
                        styleCarry = ActiveStyle{};
                    }
                    out.append(utf8.substr(i, tlen));
                    i += tlen;
                    lineStart = i;
                    continue;
                }
                i += tlen;
                continue;
            }
        }
        if (utf8[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0 && isBr) {
                out += processLineVisual(utf8.substr(lineStart, i - lineStart), stripDiacritics, styleCarry);
                out.append(utf8.substr(i, hlen));
                i += hlen;
                lineStart = i;
                continue;
            }
            if (hlen > 0) {
                i += hlen;
                continue;
            }
        }
        ++i;
    }
    if (lineStart <= utf8.size()) {
        out += processLineVisual(utf8.substr(lineStart), stripDiacritics, styleCarry);
    }
    return out;
}

std::string shapeUtf8(std::string_view utf8, ShapingMode mode, bool stripDiacritics) {
    return (mode == ShapingMode::Logical)
               ? shapeLogicalUtf8(utf8, stripDiacritics)
               : shapeVisualRtlUtf8(utf8, stripDiacritics);
}

// ---- Logical RTL Multi-Line Pre-Wrapper -------------------------------------------------------
namespace {

size_t rageTagVisualWidth(std::string_view body) noexcept {
    if (startsWithNoCase(body, "input_") ||
        startsWithNoCase(body, "inputgroup_") ||
        startsWithNoCase(body, "blip_")) {
        return 2u;
    }
    return 0u;
}

// Decodes one UTF-8 codepoint starting at s[i], advancing i by 1..4 bytes cleanly.
uint32_t decodeOneUtf8(std::string_view s, size_t& i) noexcept {
    const size_t n = s.size();
    const uint8_t b0 = static_cast<uint8_t>(s[i]);
    if (b0 < 0x80u) {
        ++i;
        return b0;
    }
    if ((b0 & 0xE0u) == 0xC0u && i + 1 < n && (static_cast<uint8_t>(s[i + 1]) & 0xC0u) == 0x80u) {
        const uint32_t cp = (static_cast<uint32_t>(b0 & 0x1Fu) << 6) |
                            static_cast<uint32_t>(static_cast<uint8_t>(s[i + 1]) & 0x3Fu);
        i += 2;
        return cp;
    }
    if ((b0 & 0xF0u) == 0xE0u && i + 2 < n &&
        (static_cast<uint8_t>(s[i + 1]) & 0xC0u) == 0x80u &&
        (static_cast<uint8_t>(s[i + 2]) & 0xC0u) == 0x80u) {
        const uint32_t cp = (static_cast<uint32_t>(b0 & 0x0Fu) << 12) |
                            (static_cast<uint32_t>(static_cast<uint8_t>(s[i + 1]) & 0x3Fu) << 6) |
                            static_cast<uint32_t>(static_cast<uint8_t>(s[i + 2]) & 0x3Fu);
        i += 3;
        return cp;
    }
    if ((b0 & 0xF8u) == 0xF0u && i + 3 < n &&
        (static_cast<uint8_t>(s[i + 1]) & 0xC0u) == 0x80u &&
        (static_cast<uint8_t>(s[i + 2]) & 0xC0u) == 0x80u &&
        (static_cast<uint8_t>(s[i + 3]) & 0xC0u) == 0x80u) {
        const uint32_t cp = (static_cast<uint32_t>(b0 & 0x07u) << 18) |
                            (static_cast<uint32_t>(static_cast<uint8_t>(s[i + 1]) & 0x3Fu) << 12) |
                            (static_cast<uint32_t>(static_cast<uint8_t>(s[i + 2]) & 0x3Fu) << 6) |
                            static_cast<uint32_t>(static_cast<uint8_t>(s[i + 3]) & 0x3Fu);
        i += 4;
        return cp;
    }
    ++i;
    return 0xFFFDu;
}

bool isZeroWidthCodepoint(uint32_t cp) noexcept {
    return isArabicDiacritic(cp) || (cp >= 0x200Cu && cp <= 0x200Fu) || cp == 0xFEFFu;
}

std::string wrapSingleParagraphLogical(std::string_view para, size_t maxVisualCols) {
    if (para.empty() || maxVisualCols == 0) return std::string(para);

    struct Word {
        std::string bytes;
        size_t      width = 0;
    };

    std::vector<Word> words;
    Word cur{};
    size_t totalWidth = 0;
    bool prevWasSpace = false;

    size_t i = 0;
    while (i < para.size()) {
        if (para[i] == '~') {
            const size_t tlen = matchRageTildeTag(para, i);
            if (tlen > 0) {
                const std::string_view body = para.substr(i + 1, tlen - 2);
                const size_t w = rageTagVisualWidth(body);
                cur.bytes.append(para.substr(i, tlen));
                cur.width += w;
                totalWidth += w;
                prevWasSpace = false;
                i += tlen;
                continue;
            }
        } else if (para[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(para, i, isBr);
            if (hlen > 0 && !isBr) {
                cur.bytes.append(para.substr(i, hlen));
                prevWasSpace = false;
                i += hlen;
                continue;
            }
        } else if (para[i] == ' ') {
            if (!cur.bytes.empty()) {
                words.push_back(std::move(cur));
                cur = Word{};
            }
            if (!prevWasSpace) ++totalWidth;
            prevWasSpace = true;
            ++i;
            continue;
        }

        const size_t start = i;
        const uint32_t cp = decodeOneUtf8(para, i);
        cur.bytes.append(para.substr(start, i - start));
        if (!isZeroWidthCodepoint(cp)) {
            ++cur.width;
            ++totalWidth;
        }
        prevWasSpace = false;
    }
    if (!cur.bytes.empty()) {
        words.push_back(std::move(cur));
    }

    // Fast path: if the whole paragraph fits inside maxVisualCols, return verbatim untouched!
    if (totalWidth <= maxVisualCols || words.size() <= 1) {
        return std::string(para);
    }

    std::string out;
    out.reserve(para.size() + 32);
    size_t lineCols = 0;
    bool lineHasWord = false;

    for (const Word& w : words) {
        if (!lineHasWord) {
            out += w.bytes;
            lineCols = w.width;
            lineHasWord = true;
        } else if (lineCols + 1u + w.width <= maxVisualCols) {
            out.push_back(' ');
            out += w.bytes;
            lineCols += 1u + w.width;
        } else {
            out += "~n~";
            out += w.bytes;
            lineCols = w.width;
            lineHasWord = true;
        }
    }
    return out;
}

size_t findFirstLineBreakPos(std::string_view s) noexcept {
    const size_t n = s.size();
    for (size_t i = 0; i < n; ++i) {
        const char c = s[i];
        if (c == '\n') return i;
        if (c == '\r' && i + 1 < n && s[i + 1] == '\n') return i;
        if (c == '~' && i + 2 < n && (s[i + 1] == 'n' || s[i + 1] == 'N') && s[i + 2] == '~') return i;
        if (c == '<') {
            bool isBr = false;
            if (matchHtmlTag(s, i, isBr) > 0 && isBr) return i;
        }
    }
    return std::string_view::npos;
}

size_t measureSingleParagraphVisualWidth(std::string_view para) noexcept {
    size_t width = 0u;
    bool prevWasSpace = false;
    size_t i = 0u;
    while (i < para.size()) {
        if (para[i] == '~') {
            const size_t tlen = matchRageTildeTag(para, i);
            if (tlen > 0u) {
                const std::string_view body = para.substr(i + 1u, tlen - 2u);
                width += rageTagVisualWidth(body);
                prevWasSpace = false;
                i += tlen;
                continue;
            }
        } else if (para[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(para, i, isBr);
            if (hlen > 0u && !isBr) {
                prevWasSpace = false;
                i += hlen;
                continue;
            }
        } else if (para[i] == ' ') {
            if (!prevWasSpace) ++width;
            prevWasSpace = true;
            ++i;
            continue;
        }
        const uint32_t cp = decodeOneUtf8(para, i);
        if (!isZeroWidthCodepoint(cp)) {
            ++width;
        }
        prevWasSpace = false;
    }
    return width;
}

size_t countVisualWords(std::string_view utf8) noexcept {
    size_t words = 0u;
    bool inWord = false;
    size_t i = 0u;
    while (i < utf8.size()) {
        const char c = utf8[i];
        if (c == ' ' || c == '\t' || c == '\r' || c == '\n') {
            inWord = false;
            ++i;
            continue;
        }
        if (c == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0u) {
                const std::string_view body = utf8.substr(i + 1u, tlen - 2u);
                if (isRageHardBoundaryTag(body)) {
                    inWord = false;
                } else if (rageTagVisualWidth(body) > 0u && !inWord) {
                    ++words;
                    inWord = true;
                }
                i += tlen;
                continue;
            }
        } else if (c == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0u) {
                if (isBr) inWord = false;
                i += hlen;
                continue;
            }
        }
        const uint32_t cp = decodeOneUtf8(utf8, i);
        if (!isZeroWidthCodepoint(cp) && !inWord) {
            ++words;
            inWord = true;
        }
    }
    return words;
}

}  // namespace

bool containsRageSpeechSplitTag(std::string_view utf8) noexcept {
    for (size_t i = 0u; i < utf8.size(); ) {
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0u) {
                const std::string_view body = utf8.substr(i + 1u, tlen - 2u);
                if (isRageSpeechSplitTag(body)) return true;
                i += tlen;
                continue;
            }
        }
        ++i;
    }
    return false;
}

bool containsRageSpeechMetaTag(std::string_view utf8) noexcept {
    for (size_t i = 0u; i < utf8.size(); ) {
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0u) {
                const std::string_view body = utf8.substr(i + 1u, tlen - 2u);
                if (isRageSpeechSplitTag(body) || equalsNoCase(body, "t") || equalsNoCase(body, "z")) {
                    return true;
                }
                i += tlen;
                continue;
            }
        }
        ++i;
    }
    return false;
}

size_t maxVisualLineWidth(std::string_view utf8) noexcept {
    if (utf8.empty()) return 0u;
    size_t maxW = 0u;
    size_t paraStart = 0u;
    size_t i = 0u;
    while (i < utf8.size()) {
        if (utf8[i] == '\n') {
            maxW = (std::max)(maxW, measureSingleParagraphVisualWidth(utf8.substr(paraStart, i - paraStart)));
            ++i;
            paraStart = i;
            continue;
        }
        if (utf8[i] == '\r' && i + 1u < utf8.size() && utf8[i + 1u] == '\n') {
            maxW = (std::max)(maxW, measureSingleParagraphVisualWidth(utf8.substr(paraStart, i - paraStart)));
            i += 2u;
            paraStart = i;
            continue;
        }
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0u) {
                const std::string_view body = utf8.substr(i + 1u, tlen - 2u);
                if (isRageHardBoundaryTag(body)) {
                    maxW = (std::max)(maxW, measureSingleParagraphVisualWidth(utf8.substr(paraStart, i - paraStart)));
                    i += tlen;
                    paraStart = i;
                    continue;
                }
                i += tlen;
                continue;
            }
        }
        if (utf8[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0u && isBr) {
                maxW = (std::max)(maxW, measureSingleParagraphVisualWidth(utf8.substr(paraStart, i - paraStart)));
                i += hlen;
                paraStart = i;
                continue;
            }
            if (hlen > 0u) {
                i += hlen;
                continue;
            }
        }
        ++i;
    }
    if (paraStart <= utf8.size()) {
        maxW = (std::max)(maxW, measureSingleParagraphVisualWidth(utf8.substr(paraStart)));
    }
    return maxW;
}

bool isDialogueSentenceText(std::string_view utf8) noexcept {
    if (utf8.empty()) return false;
    bool hasPunct = false;
    size_t i = 0u;
    while (i < utf8.size()) {
        const char c = utf8[i];
        if (c == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0u) {
                i += tlen;
                continue;
            }
        } else if (c == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0u) {
                i += hlen;
                continue;
            }
        }
        const uint32_t cp = decodeOneUtf8(utf8, i);
        if (cp == '.' || cp == '?' || cp == '!' || cp == 0x061Fu) {
            hasPunct = true;
            break;
        }
    }
    return hasPunct && countVisualWords(utf8) >= 3u;
}

bool isExcludedNonDialogueTable(uint32_t tableHash) noexcept {
    switch (tableHash) {
        case 0xDB982272u:  // global UI / menus / tutorials
        case 0xB72C255Cu:  // WhatUp / social media posts
        case 0x990CAFBCu:  // vehicle liveries / cosmetics
        case 0x8868DE77u:  // clothing / colors
        case 0xA6D93246u:  // radio / music track titles
        case 0xFA0954F4u:  // vehicle / clothing categories
        case 0xDE34EE24u:  // character/item variants
        case 0x59CA1380u:  // hairstyles
        case 0x85B6FB16u:  // vehicle names & shop descriptions
        case 0xE8232C08u:  // wildlife / hunting quality labels
        case 0x19992A8Bu:  // weapon names
        case 0xB0382EFCu:  // drinks / food menu items
        case 0x12721E70u:  // weapon attachments
        case 0xB5C5CBEAu:  // mission objective / UI labels
        case 0xA4FEB6F7u:  // settings / HUD labels
            return true;
        default:
            return false;
    }
}

bool isExplicitDialogueTable(uint32_t tableHash) noexcept {
    switch (tableHash) {
        case 0x257E5BACu:  // Jason dialogue
        case 0x2FE5AF54u:  // Lucia dialogue
        case 0x63D0BDFEu:  // Core character/activity dialogue
        case 0xA2F7181Du:
        case 0x2264349Cu:
        case 0x644F26A9u:
        case 0x7B851649u:
        case 0x86BE2FADu:
        case 0xEDB88A5Fu:
        case 0x06C17671u:
        case 0x81E2C3B7u:
        case 0x832CA524u:
        case 0x6A843FCAu:
        case 0x1A8E0B6Bu:
        case 0xE186FDC7u:
        case 0xA4A6F907u:  // Taxi dialogue
        case 0xF77CB3D5u:  // Mission dialogue
        case 0xBCF96775u:  // Phone dialogue
        case 0xB6BFA14Bu:
        case 0xCDB3AC8Fu:
            return true;
        default:
            return false;
    }
}

size_t inferWrapColsForTable(uint32_t tableHash, std::string_view text, bool tableMarkedDialogue) noexcept {
    if (tableHash == 0xB72C255Cu) {  // WhatUp / Phone social messages
        return 32u;
    }
    if (tableHash == 0xDB982272u) {  // global UI: wrap only help/tutorial paragraphs, keep short menu headers unwrapped
        if (text.find("~INPUT_") != std::string_view::npos || text.size() >= 110u) {
            return 40u;
        }
        return 0u;
    }
    if (isExplicitDialogueTable(tableHash)) {
        return 50u;
    }
    if (isExcludedNonDialogueTable(tableHash)) {
        return 0u;
    }
    // Any single entry containing timed/repeated speech-split tags (~sl:, ~lr:, ~rp~) is dialogue -> 50 cols.
    if (containsRageSpeechSplitTag(text)) {
        return 50u;
    }
    // For ALL other tables (ambient/character tables + newly dumped story000 cutscene tables):
    // wrap at 50 cols if the table is dialogue-like OR this entry is a long multi-word sentence (> 50 visual cols).
    if (tableHash != 0u) {
        if (tableMarkedDialogue) {
            return 50u;
        }
        if (maxVisualLineWidth(text) > 50u && countVisualWords(text) >= 3u) {
            return 50u;
        }
    }
    return 0u;
}

std::string wrapRtlLogical(std::string_view utf8, size_t maxVisualCols) {
    if (utf8.empty() || maxVisualCols == 0) return std::string(utf8);

    std::string out;
    out.reserve(utf8.size() + 32);
    size_t paraStart = 0;
    size_t i = 0;

    while (i < utf8.size()) {
        if (utf8[i] == '\n') {
            out += wrapSingleParagraphLogical(utf8.substr(paraStart, i - paraStart), maxVisualCols);
            out.push_back('\n');
            ++i;
            paraStart = i;
            continue;
        }
        if (utf8[i] == '\r' && i + 1 < utf8.size() && utf8[i + 1] == '\n') {
            out += wrapSingleParagraphLogical(utf8.substr(paraStart, i - paraStart), maxVisualCols);
            out += "\r\n";
            i += 2;
            paraStart = i;
            continue;
        }
        if (utf8[i] == '~') {
            const size_t tlen = matchRageTildeTag(utf8, i);
            if (tlen > 0) {
                const std::string_view body = utf8.substr(i + 1, tlen - 2);
                if (isRageHardBoundaryTag(body)) {
                    out += wrapSingleParagraphLogical(utf8.substr(paraStart, i - paraStart), maxVisualCols);
                    out.append(utf8.substr(i, tlen));
                    i += tlen;
                    paraStart = i;
                    continue;
                }
                i += tlen;
                continue;
            }
        }
        if (utf8[i] == '<') {
            bool isBr = false;
            const size_t hlen = matchHtmlTag(utf8, i, isBr);
            if (hlen > 0 && isBr) {
                out += wrapSingleParagraphLogical(utf8.substr(paraStart, i - paraStart), maxVisualCols);
                out.append(utf8.substr(i, hlen));
                i += hlen;
                paraStart = i;
                continue;
            }
            if (hlen > 0) {
                i += hlen;
                continue;
            }
        }
        ++i;
    }
    if (paraStart <= utf8.size()) {
        out += wrapSingleParagraphLogical(utf8.substr(paraStart), maxVisualCols);
    }
    return out;
}

// ---- SubtitleFormatSpeaker Already-Arabic Speaker Reorderer -----------------------------------
bool reorderAlreadyArabicSpeakerLine(std::string_view raw, char* dst, size_t dstCap) noexcept {
    if (!dst || dstCap < 2 || raw.size() < 8 || raw[0] != '~') return false;

    // 1. Match leading RAGE color tag (e.g. "~HC_0xFFAA00~", "~r~", "~COLOR_...~")
    const size_t tagLen = matchRageTildeTag(raw, 0);
    if (tagLen < 3 || tagLen > 48) return false;
    const std::string_view colorBody = raw.substr(1, tagLen - 2);
    if (!isRageColorStateTag(colorBody)) return false;

    // 2. Find ":~s~" (or ":~S~") delimiter closing the speaker prefix (no line breaks inside speaker)
    size_t colonPos = std::string_view::npos;
    const size_t spkStart = tagLen;
    const size_t spkMaxEnd = (std::min)(raw.size(), spkStart + 132u);
    for (size_t k = spkStart; k + 4 <= spkMaxEnd; ++k) {
        if (raw[k] == '\n' || raw[k] == '\r') return false;
        if (raw[k] == '~' && k + 2 < raw.size() && (raw[k + 1] == 'n' || raw[k + 1] == 'N') && raw[k + 2] == '~') {
            return false;
        }
        if (raw[k] == ':' && raw[k + 1] == '~' &&
            (raw[k + 2] == 's' || raw[k + 2] == 'S') && raw[k + 3] == '~') {
            colonPos = k;
            break;
        }
    }
    if (colonPos == std::string_view::npos || colonPos <= spkStart) return false;

    const std::string_view colorTag = raw.substr(0, tagLen);
    std::string_view spk = raw.substr(spkStart, colonPos - spkStart);
    while (!spk.empty() && spk.front() == ' ') spk.remove_prefix(1);
    while (!spk.empty() && spk.back() == ' ')  spk.remove_suffix(1);
    if (spk.empty()) return false;

    size_t bodyStart = colonPos + 4u;
    if (bodyStart < raw.size() && raw[bodyStart] == ' ') ++bodyStart;
    if (bodyStart >= raw.size()) return false;
    const std::string_view body = raw.substr(bodyStart);

    // 3. Only reorder when body ALREADY contains Arabic (avoid touching English lines!)
    if (!containsArabic(body)) return false;

    // 4. Split at first line break and place colored speaker at the visual RIGHT of line 1
    //    WITHOUT re-shaping (prevents double-shaping already-VisualRtl Arabic from FindEntry!).
    const size_t brk = findFirstLineBreakPos(body);
    const std::string_view line1 = (brk == std::string_view::npos) ? body : body.substr(0, brk);
    const std::string_view rest  = (brk == std::string_view::npos) ? std::string_view{} : body.substr(brk);

    // Fail closed if output won't fit completely (including NUL) so we NEVER truncate mid-RAGE color tag!
    // Output layout: <line1> + " " (1) + <colorTag> + ":" (1) + <spk> + "~s~" (3) + <rest> + '\0'
    constexpr size_t kFixedOverhead = 5u;
    const size_t maxBytes = dstCap - 1u;
    if (maxBytes < kFixedOverhead) return false;
    size_t rem = maxBytes - kFixedOverhead;
    if (line1.size() > rem) return false;
    rem -= line1.size();
    if (colorTag.size() > rem) return false;
    rem -= colorTag.size();
    if (spk.size() > rem) return false;
    rem -= spk.size();
    if (rest.size() > rem) return false;

    size_t pos = 0;
    auto copyExact = [&](std::string_view sv) noexcept {
        if (!sv.empty()) {
            std::memcpy(dst + pos, sv.data(), sv.size());
            pos += sv.size();
        }
    };
    copyExact(line1);
    dst[pos++] = ' ';
    copyExact(colorTag);
    dst[pos++] = ':';
    copyExact(spk);
    std::memcpy(dst + pos, "~s~", 3u);
    pos += 3u;
    copyExact(rest);
    dst[pos] = '\0';
    return pos > 0;
}

std::string reorderAlreadyArabicSpeakerLine(std::string_view raw) {
    std::string buf(raw.size() + 32u, '\0');
    if (reorderAlreadyArabicSpeakerLine(raw, buf.data(), buf.size())) {
        buf.resize(std::strlen(buf.data()));
        return buf;
    }
    return std::string(raw);
}

// ---- Scaleform GFx::Translator::OnBidirectionalText UTF-16 Helper -----------------------------
size_t shapeBidiUtf16(const uint16_t* srcText, size_t len,
                      uint16_t* dstText, size_t dstCap,
                      uint32_t* indexMap,
                      bool* mirrorBits) noexcept {
    if (!srcText || !dstText || len == 0 || dstCap == 0) return 0;

    bool hasAr = false;
    for (size_t i = 0; i < len; ++i) {
        if (isArabicCodepoint(srcText[i])) {
            hasAr = true;
            break;
        }
    }
    if (!hasAr) {
        const size_t n = (std::min)(len, dstCap);
        for (size_t i = 0; i < n; ++i) {
            dstText[i] = srcText[i];
            if (indexMap) indexMap[i] = static_cast<uint32_t>(i);
            if (mirrorBits) mirrorBits[i] = false;
        }
        return n;
    }

    try {
    // Decode UTF-16 into UTF-32 keeping surrogate pairs atomic and tracking exact UTF-16 source indices.
    std::vector<uint32_t> raw;
    std::vector<uint32_t> rawSrcIdx;
    raw.reserve(len);
    rawSrcIdx.reserve(len);
    for (size_t i = 0; i < len; ++i) {
        const uint16_t u0 = srcText[i];
        if (u0 >= 0xD800u && u0 <= 0xDBFFu && i + 1 < len) {
            const uint16_t u1 = srcText[i + 1];
            if (u1 >= 0xDC00u && u1 <= 0xDFFFu) {
                const uint32_t cp = 0x10000u +
                                    ((static_cast<uint32_t>(u0 - 0xD800u) << 10) |
                                     static_cast<uint32_t>(u1 - 0xDC00u));
                raw.push_back(cp);
                rawSrcIdx.push_back(static_cast<uint32_t>(i));
                ++i;
                continue;
            }
        }
        raw.push_back(u0);
        rawSrcIdx.push_back(static_cast<uint32_t>(i));
    }

    std::vector<uint32_t> shaped;
    std::vector<uint32_t> shapedRawIdx;
    std::vector<int32_t>  shapedAbsorbedRawIdx;
    shapeCodepointRun(raw, false, shaped, &shapedRawIdx, &shapedAbsorbedRawIdx);

    struct UnitCluster {
        uint32_t              baseCp = 0u;           // BMP or supplementary (> 0xFFFF)
        uint32_t              baseSrcIdx = 0u;       // Original UTF-16 index of baseCp (or high surrogate)
        bool                  hasLigSkip = false;    // True if Lam-Alef contracted an Alef
        uint32_t              ligSkipSrcIdx = 0u;    // Original UTF-16 index of absorbed Alef
        std::vector<uint16_t> marks;
        std::vector<uint32_t> markSrcIdx;
        BidiClass             cls = BidiClass::N;
        uint8_t               level = 1u;
        bool                  mirrored = false;
    };

    std::vector<UnitCluster> clusters;
    clusters.reserve(shaped.size());
    for (size_t i = 0; i < shaped.size(); ++i) {
        const uint32_t cp = shaped[i];
        const uint32_t origIdx = rawSrcIdx[shapedRawIdx[i]];
        if (isArabicDiacritic(cp) && !clusters.empty()) {
            clusters.back().marks.push_back(static_cast<uint16_t>(cp));
            clusters.back().markSrcIdx.push_back(origIdx);
            continue;
        }
        UnitCluster uc;
        uc.baseCp = cp;
        uc.baseSrcIdx = origIdx;
        if (shapedAbsorbedRawIdx[i] >= 0) {
            uc.hasLigSkip = true;
            uc.ligSkipSrcIdx = rawSrcIdx[static_cast<size_t>(shapedAbsorbedRawIdx[i])];
        }
        uc.cls = classifyCodepoint(cp);
        clusters.push_back(std::move(uc));
    }

    // Reuse identical BiDi resolution rules (including N0 paired brackets) on clusters.
    std::vector<VisualAtom> tmp(clusters.size());
    for (size_t i = 0; i < clusters.size(); ++i) {
        tmp[i].baseCp = clusters[i].baseCp;
        tmp[i].cls = clusters[i].cls;
    }
    resolveBidiLevelsRtl(tmp);
    for (size_t i = 0; i < clusters.size(); ++i) {
        clusters[i].level = tmp[i].level;
        if ((clusters[i].level & 1u) != 0u && clusters[i].baseCp < 0x10000u) {
            const uint32_t m = mirrorBracket(clusters[i].baseCp);
            if (m != clusters[i].baseCp) {
                clusters[i].baseCp = m;
                clusters[i].mirrored = true;
            }
        }
    }

    // L2 reorder: reverse level >= 2 runs, then reverse whole sequence.
    size_t i = 0;
    while (i < clusters.size()) {
        if (clusters[i].level >= 2u) {
            size_t j = i + 1;
            while (j < clusters.size() && clusters[j].level >= 2u) ++j;
            std::reverse(clusters.begin() + static_cast<ptrdiff_t>(i),
                         clusters.begin() + static_cast<ptrdiff_t>(j));
            i = j;
        } else {
            ++i;
        }
    }
    std::reverse(clusters.begin(), clusters.end());

    size_t outPos = 0;
    auto emitUnit = [&](uint16_t u, uint32_t srcI, bool mir) {
        if (outPos >= dstCap) return;
        dstText[outPos] = u;
        if (indexMap) indexMap[outPos] = srcI;
        if (mirrorBits) mirrorBits[outPos] = mir;
        ++outPos;
    };
    for (const UnitCluster& uc : clusters) {
        if (outPos >= dstCap) break;
        if (uc.baseCp >= 0x10000u) {
            const uint32_t adj = uc.baseCp - 0x10000u;
            const uint16_t hi = static_cast<uint16_t>(0xD800u + (adj >> 10));
            const uint16_t lo = static_cast<uint16_t>(0xDC00u + (adj & 0x3FFu));
            emitUnit(hi, uc.baseSrcIdx, false);
            emitUnit(lo, uc.baseSrcIdx + 1u, false);
        } else {
            emitUnit(static_cast<uint16_t>(uc.baseCp), uc.baseSrcIdx, uc.mirrored);
            if (uc.hasLigSkip) {
                emitUnit(0xFFFFu, uc.ligSkipSrcIdx, false);
            }
        }
        for (size_t m = 0; m < uc.marks.size() && outPos < dstCap; ++m) {
            emitUnit(uc.marks[m], uc.markSrcIdx[m], false);
        }
    }
    return outPos;
    } catch (...) {
        return 0;
    }
}

}  // namespace av::shaper
