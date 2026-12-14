#pragma once
// ArabicVice - C++20 Arabic Contextual Shaper, BiDi Visual Reorderer & RAGE Tag Preserver
// Pure, thread-safe, zero-global-state UTF-8 / UTF-32 / UTF-16 Arabic text shaping engine.
#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

namespace av::shaper {

// ---- UTF-8 <-> UTF-32 Codec (malformed-sequence safe) -----------------------------------------
// Decodes valid UTF-8 into UTF-32 codepoints; skips/rejects overlong, surrogate, or truncated sequences.
std::vector<uint32_t> utf8ToUtf32(std::string_view utf8);

// Encodes UTF-32 codepoints back to UTF-8 (skips surrogates and > 0x10FFFF).
std::string utf32ToUtf8(const std::vector<uint32_t>& cps);
void appendUtf8(std::string& out, uint32_t cp);

// Fast check: returns true if utf8 contains any Arabic script / presentation-form codepoint.
bool containsArabic(std::string_view utf8) noexcept;

// Codepoint helpers
bool isArabicLetter(uint32_t cp) noexcept;
bool isArabicDiacritic(uint32_t cp) noexcept;
bool isArabicTransparent(uint32_t cp) noexcept;
uint32_t mirrorBracket(uint32_t cp) noexcept;

// ---- Output Modes -----------------------------------------------------------------------------
enum class ShapingMode : uint8_t {
    VisualRtl = 0,  // Visual-order UTF-8 (Presentation Forms-B + per-line RTL BiDi + RAGE tag safe)
    Logical   = 1,  // Logical-order UTF-8 with contextual shaping & Lam-Alef ligatures (for native BiDi)
};

// Mode 1: Contextual shaping (Presentation Forms-B + all 4 Lam-Alef ligatures) keeping logical order.
// Preserves all RAGE (~...~) and HTML (<C>, <FONT ...>, etc.) tags untouched.
std::string shapeLogicalUtf8(std::string_view utf8, bool stripDiacritics = false);

// Mode 2: Full contextual shaping + per-line BiDi visual RTL ordering + bracket mirroring,
// preserving all RAGE color/icon/value tags (~INPUT_...~, ~r~...~s~, ~1~, ~n~, <C>...</C>, etc.).
// Fast-paths pure ASCII/non-Arabic strings untouched.
std::string shapeVisualRtlUtf8(std::string_view utf8, bool stripDiacritics = false);

// Convenience dispatcher based on configured ShapingMode.
std::string shapeUtf8(std::string_view utf8, ShapingMode mode, bool stripDiacritics = false);

// Logical RTL Multi-Line Pre-Wrapper:
// Inserts ~n~ breaks at whitespace word boundaries BEFORE shapeVisualRtlUtf8 so Scaleform
// renders multi-line Arabic paragraphs top-to-bottom instead of bottom-to-top.
// - maxVisualCols == 0 returns utf8 unchanged.
// - Preserves explicit breaks (~n~, \n, <br>, <br/>) and speech boundaries (~sl:, ~lr:, ~rp~, ~t~, ~z~),
//   never splits inside ~...~ or <...> tags.
// - Visual widths: ~INPUT_*~/~INPUTGROUP_*~/~BLIP_*~ = 2 cols; color/style/HTML tags = 0 cols;
//   combining Arabic diacritics (tashkeel) and zero-width marks = 0 cols.
std::string wrapRtlLogical(std::string_view utf8, size_t maxVisualCols);

// Speech-tag & visual-width inspection helpers (used by avpack_builder --wrap-by-table & tests):
bool containsRageSpeechSplitTag(std::string_view utf8) noexcept;  // ~sl:...~, ~lr:...~, ~rp~
bool containsRageSpeechMetaTag(std::string_view utf8) noexcept;   // ~sl:...~, ~lr:...~, ~rp~, ~t~, ~z~
size_t maxVisualLineWidth(std::string_view utf8) noexcept;
bool isDialogueSentenceText(std::string_view utf8) noexcept;
bool isExcludedNonDialogueTable(uint32_t tableHash) noexcept;
bool isExplicitDialogueTable(uint32_t tableHash) noexcept;
size_t inferWrapColsForTable(uint32_t tableHash, std::string_view text, bool tableMarkedDialogue = false) noexcept;

// Reorders a SubtitleFormatSpeaker ("~HC_0x...~<spk>:~s~ <body>") line whose <body> ALREADY
// contains Arabic (e.g. translated earlier via CTextDatabase::FindEntry) so the colored speaker
// prefix renders on the visual RIGHT of line 1 without double-shaping:
//   "<line1_body> ~HC_0x...~:<spk>~s~<rest_of_lines>"
// Returns true and writes NUL-terminated UTF-8-safe output to dst if reordered; false otherwise.
bool reorderAlreadyArabicSpeakerLine(std::string_view raw, char* dst, size_t dstCap) noexcept;
std::string reorderAlreadyArabicSpeakerLine(std::string_view raw);

// ---- Scaleform GFx::Translator::OnBidirectionalText (UTF-16) Helper ---------------------------
// Shapes & visually reorders a UTF-16 text span (preserving surrogate pairs atomically) producing:
//   - dstText[0..outLen-1]   : shaped visual UTF-16 code units (Presentation Forms-B + Lam-Alef;
//                              contracted Lam-Alef Alef slots emit Scaleform's 0xFFFF skip sentinel)
//   - indexMap[0..outLen-1]  : original logical index in [0..len-1] for each output unit
//   - mirrorBits[0..outLen-1]: true if bracket mirroring was applied to that output unit
// Returns outLen == min(len, dstCap). Safe on nullptr optional arrays (indexMap / mirrorBits).
size_t shapeBidiUtf16(const uint16_t* srcText, size_t len,
                      uint16_t* dstText, size_t dstCap,
                      uint32_t* indexMap = nullptr,
                      bool* mirrorBits = nullptr) noexcept;

}  // namespace av::shaper
