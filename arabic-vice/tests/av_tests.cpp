// ArabicVice - Comprehensive Standalone Host Verification Suite (av_tests.exe)
#include <windows.h>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <sstream>
#include <string>
#include <thread>
#include <unordered_set>
#include <vector>

#include "arabic_shaper.h"
#include "config.h"
#include "gdi_font.h"
#include "hooks.h"
#include "pack_crypto.h"
#include "scaleform_font.h"
#include "text_dumper.h"
#include "text_pack.h"
#include "version.h"

namespace {

int g_passed = 0;
int g_failed = 0;

void checkImpl(bool cond, const char* expr, int line) {
    if (cond) {
        ++g_passed;
    } else {
        ++g_failed;
        std::printf("[FAIL] line %d: %s\n", line, expr);
    }
}

#define CHECK(expr) checkImpl((expr), #expr, __LINE__)

std::vector<uint32_t> cps(std::string_view s) {
    return av::shaper::utf8ToUtf32(s);
}

std::wstring avTestTempPath(const wchar_t* filename) {
    wchar_t tmp[MAX_PATH]{};
    const DWORD n = GetTempPathW(MAX_PATH, tmp);
    std::wstring dir = (n > 0 && n < MAX_PATH) ? std::wstring(tmp, n) : std::wstring(L".\\");
    if (!dir.empty() && dir.back() != L'\\' && dir.back() != L'/') dir.push_back(L'\\');
    return dir + filename;
}

std::wstring avTestSourcePath(const wchar_t* relPath) {
    // Check current working directory first (e.g. CI working-directory: arabic-vice),
    // then walk up from the test executable directory (e.g. build/Release/av_tests.exe -> ../../).
    if (GetFileAttributesW(relPath) != INVALID_FILE_ATTRIBUTES) {
        return std::wstring(relPath);
    }
    wchar_t exePath[MAX_PATH]{};
    const DWORD len = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    if (len > 0 && len < MAX_PATH) {
        std::wstring dir(exePath, len);
        for (int up = 0; up < 4; ++up) {
            const size_t slash = dir.find_last_of(L"\\/");
            if (slash == std::wstring::npos) break;
            dir.resize(slash);
            const std::wstring candidate = dir + L"\\" + relPath;
            if (GetFileAttributesW(candidate.c_str()) != INVALID_FILE_ATTRIBUTES) {
                return candidate;
            }
        }
    }
#ifdef AV_TEST_SOURCE_DIR
    {
        const std::wstring srcCandidate = std::wstring(AV_TEST_SOURCE_DIR) + L"/" + relPath;
        if (GetFileAttributesW(srcCandidate.c_str()) != INVALID_FILE_ATTRIBUTES) {
            return srcCandidate;
        }
    }
#endif
    return std::wstring(relPath);
}

// ---- 1. UTF-8 <-> UTF-32 Codec & Malformed Input Resilience -----------------------------------
void testUtf8Codec() {
    const std::string sample = "Hello \xD9\x85\xD8\xB1\xD8\xAD\xD8\xA8\xD8\xA7 \xF0\x9F\x8C\xB4!";
    const auto decoded = av::shaper::utf8ToUtf32(sample);
    CHECK(decoded.size() == 14);
    CHECK(av::shaper::utf32ToUtf8(decoded) == sample);
    CHECK(av::shaper::containsArabic(sample));
    CHECK(!av::shaper::containsArabic("Pure ASCII 12345 ~INPUT_CONTEXT~"));
    CHECK(!av::shaper::containsArabic(""));

    // Reject overlong 2-byte NUL (C0 80), overlong 3-byte '/' (E0 80 AF), UTF-16 surrogate (ED A0 80),
    // truncated 3-byte (E0 A4 before FF), invalid 0xFF, and stray continuation 0x80
    const std::string bad("\xC0\x80\xE0\x80\xAF\xED\xA0\x80\xE0\xA4\xFF\x80" "OK", 14);
    const auto safe = av::shaper::utf8ToUtf32(bad);
    CHECK(av::shaper::utf32ToUtf8(safe) == "OK");

    // Empty & ASCII fast paths preserve byte-for-byte identity
    CHECK(av::shaper::shapeLogicalUtf8("").empty());
    CHECK(av::shaper::shapeVisualRtlUtf8("").empty());
    CHECK(av::shaper::shapeVisualRtlUtf8("Vice City 100% ~r~Test~s~") == "Vice City 100% ~r~Test~s~");
}

// ---- 2. Arabic Contextual Shaping (4 Forms, Right-Joining, All 4 Lam-Alef, Diacritics) --------
void testArabicContextualShaping() {
    // Isolated single letters & non-joining Hamza
    CHECK(cps(av::shaper::shapeLogicalUtf8("\xD8\xA1")) == std::vector<uint32_t>{0xFE80u});  // ء
    CHECK(cps(av::shaper::shapeLogicalUtf8("\xD8\xA8")) == std::vector<uint32_t>{0xFE8Fu});  // ب isolated

    // Dual-joining 3-letter word: كتب (ك initial, ت medial, ب final)
    const auto ktb = cps(av::shaper::shapeLogicalUtf8("\xD9\x83\xD8\xAA\xD8\xA8"));
    CHECK(ktb == (std::vector<uint32_t>{0xFEDBu, 0xFE98u, 0xFE90u}));

    // Right-joining breaks: درب (د, ر, ب all isolated) vs مدرب (م init, د final, ر iso, ب iso)
    const auto drb = cps(av::shaper::shapeLogicalUtf8("\xD8\xAF\xD8\xB1\xD8\xA8"));
    CHECK(drb == (std::vector<uint32_t>{0xFEA9u, 0xFEADu, 0xFE8Fu}));
    const auto mdrb = cps(av::shaper::shapeLogicalUtf8("\xD9\x85\xD8\xAF\xD8\xB1\xD8\xA8"));
    CHECK(mdrb == (std::vector<uint32_t>{0xFEE3u, 0xFEAAu, 0xFEADu, 0xFE8Fu}));

    // Right-joining set check: ا ذ ز و ة ى آ أ إ ؤ after ب (all take final form, do NOT join next ب)
    const uint32_t rightLetters[10] = {0x0627u, 0x0630u, 0x0632u, 0x0648u, 0x0629u,
                                       0x0649u, 0x0622u, 0x0623u, 0x0625u, 0x0624u};
    const uint32_t expectedFinal[10] = {0xFE8Eu, 0xFEACu, 0xFEB0u, 0xFEEEu, 0xFE94u,
                                        0xFEF0u, 0xFE82u, 0xFE84u, 0xFE88u, 0xFE86u};
    for (int i = 0; i < 10; ++i) {
        std::vector<uint32_t> seq = {0x0628u, rightLetters[i], 0x0628u};
        const auto shaped = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8(seq)));
        CHECK(shaped.size() == 3);
        CHECK(shaped[0] == 0xFE91u);             // ب initial
        CHECK(shaped[1] == expectedFinal[i]);    // right-joining final
        CHECK(shaped[2] == 0xFE8Fu);             // following ب MUST be isolated!
    }

    // All 4 mandatory Lam-Alef ligatures (isolated AND final after dual-joining ب)
    struct LigCase { uint32_t alef; uint32_t iso; uint32_t fin; };
    const LigCase ligs[4] = {
        {0x0622u, 0xFEF5u, 0xFEF6u},  // لآ
        {0x0623u, 0xFEF7u, 0xFEF8u},  // لأ
        {0x0625u, 0xFEF9u, 0xFEFAu},  // لإ
        {0x0627u, 0xFEFBu, 0xFEFCu},  // لا
    };
    for (const LigCase& lc : ligs) {
        const auto isoRes = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x0644u, lc.alef})));
        CHECK(isoRes == std::vector<uint32_t>{lc.iso});
        const auto finRes = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x0628u, 0x0644u, lc.alef})));
        CHECK(finRes == (std::vector<uint32_t>{0xFE91u, lc.fin}));
        // Following letter after Lam-Alef must be isolated (Lam-Alef is right-joining!)
        const auto afterRes = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x0644u, lc.alef, 0x0645u})));
        CHECK(afterRes == (std::vector<uint32_t>{lc.iso, 0xFEE1u}));
    }

    // Transparent diacritics (tashkeel): كَتَبَ joins cleanly across fatha U+064E, and لَإ still ligates!
    const auto ktbTashkeel = cps(av::shaper::shapeLogicalUtf8(
        av::shaper::utf32ToUtf8({0x0643u, 0x064Eu, 0x062Au, 0x064Eu, 0x0628u, 0x064Eu}), false));
    CHECK(ktbTashkeel == (std::vector<uint32_t>{0xFEDBu, 0x064Eu, 0xFE98u, 0x064Eu, 0xFE90u, 0x064Eu}));
    const auto ktbStripped = cps(av::shaper::shapeLogicalUtf8(
        av::shaper::utf32ToUtf8({0x0643u, 0x064Eu, 0x062Au, 0x064Eu, 0x0628u, 0x064Eu}), true));
    CHECK(ktbStripped == (std::vector<uint32_t>{0xFEDBu, 0xFE98u, 0xFE90u}));
    const auto lamTashkeelAlef = cps(av::shaper::shapeLogicalUtf8(
        av::shaper::utf32ToUtf8({0x0644u, 0x064Eu, 0x0625u}), false));
    CHECK(lamTashkeelAlef == (std::vector<uint32_t>{0xFEF9u, 0x064Eu}));

    // Tatweel (U+0640) causes left & right joining: بـت -> ب(init) + ـ + ت(final)
    const auto tat = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x0628u, 0x0640u, 0x062Au})));
    CHECK(tat == (std::vector<uint32_t>{0xFE91u, 0x0640u, 0xFE96u}));

    // ZWJ (U+200D) is join-causing (Joining_Type=C), NOT transparent and NOT an Arabic letter
    CHECK(!av::shaper::isArabicTransparent(0x200Du));
    CHECK(!av::shaper::isArabicLetter(0x200Du));
    CHECK(cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x0628u, 0x200Du}))) ==
          (std::vector<uint32_t>{0xFE91u, 0x200Du}));
    CHECK(cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x200Du, 0x0628u}))) ==
          (std::vector<uint32_t>{0x200Du, 0xFE90u}));
    CHECK(cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x200Du, 0x0628u, 0x200Du}))) ==
          (std::vector<uint32_t>{0x200Du, 0xFE92u, 0x200Du}));

    // Extended letters: پ چ ژ گ ڤ ک ی
    const auto ext = cps(av::shaper::shapeLogicalUtf8(av::shaper::utf32ToUtf8({0x067Eu, 0x06AFu})));
    CHECK(ext == (std::vector<uint32_t>{0xFB58u, 0xFB93u}));
}

// ---- 3. Visual RTL BiDi, Mixed Runs, Mirroring & RAGE Tag Protection --------------------------
void testVisualRtlAndRageMarkup() {
    // Pure Arabic word: كتب -> visual order is [ب final, ت medial, ك initial]
    const auto visKtb = cps(av::shaper::shapeVisualRtlUtf8("\xD9\x83\xD8\xAA\xD8\xA8"));
    CHECK(visKtb == (std::vector<uint32_t>{0xFE90u, 0xFE98u, 0xFEDBu}));

    // Combining diacritic stays AFTER its base glyph even when base glyphs reverse visually!
    // كَب -> visual: [ب final, ك initial, fatha]
    const auto visDiac = cps(av::shaper::shapeVisualRtlUtf8(av::shaper::utf32ToUtf8({0x0643u, 0x064Eu, 0x0628u})));
    CHECK(visDiac == (std::vector<uint32_t>{0xFE90u, 0xFEDBu, 0x064Eu}));

    // Mixed Arabic + English phrase: "مرحبا Vice City هنا" -> "Vice City" stays intact LTR!
    const std::string mixedEn = av::shaper::shapeVisualRtlUtf8("مرحبا Vice City هنا");
    CHECK(mixedEn.find("Vice City") != std::string::npos);
    // Visually: "هنا" (leftmost) -> "Vice City" (middle) -> "مرحبا" (rightmost)
    const size_t posVc = mixedEn.find("Vice City");
    CHECK(posVc > 0 && posVc + 9 < mixedEn.size());

    // Mixed Arabic + numbers & currency: "المبلغ $1,250 بنسبة 100%"
    const std::string mixedNum = av::shaper::shapeVisualRtlUtf8("المبلغ $1,250 بنسبة 100%");
    CHECK(mixedNum.find("$1,250") != std::string::npos);
    CHECK(mixedNum.find("100%") != std::string::npos);
    CHECK(mixedNum.find("100%") < mixedNum.find("$1,250"));  // Visually 100% is left of $1,250!

    // Bracket mirroring in RTL context: "(تأكيد)" -> '(' mirrored to ')' and reversed to visual '(' on left, ')' on right
    const auto visParen = cps(av::shaper::shapeVisualRtlUtf8("(تأكيد)"));
    CHECK(!visParen.empty());
    CHECK(visParen.front() == '(');
    CHECK(visParen.back() == ')');

    // RAGE button/placeholder tags NEVER reversed or mangled:
    const std::string btn = av::shaper::shapeVisualRtlUtf8("اضغط ~INPUT_CONTEXT~ للدخول");
    CHECK(btn.find("~INPUT_CONTEXT~") != std::string::npos);
    CHECK(btn.find("~TXETNOC_TUPNI~") == std::string::npos);
    const std::string valTag = av::shaper::shapeVisualRtlUtf8("السعر ~1~ دولار");
    CHECK(valTag.find("~1~") != std::string::npos);

    // RAGE color tag state preservation: "اضغط ~r~إلغاء~s~ للخروج"
    // Red color MUST wrap shaped/reversed "إلغاء", NOT "اضغط" or "للخروج"!
    const std::string colored = av::shaper::shapeVisualRtlUtf8("اضغط ~r~إلغاء~s~ للخروج");
    const size_t rPos = colored.find("~r~");
    const size_t sPos = colored.find("~s~");
    CHECK(rPos != std::string::npos && sPos != std::string::npos && rPos < sPos);
    const std::string redSpan = colored.substr(rPos + 3, sPos - (rPos + 3));
    const std::string expectedCancelVis = av::shaper::shapeVisualRtlUtf8("إلغاء");
    CHECK(redSpan == expectedCancelVis);

    // Multi-line ~n~ preserves line order (line 1 before ~n~, line 2 after ~n~) AND carries color across ~n~!
    const std::string multi = av::shaper::shapeVisualRtlUtf8("~r~سطر أول~n~سطر ثاني~s~");
    const size_t nlPos = multi.find("~n~");
    CHECK(nlPos != std::string::npos);
    CHECK(multi.substr(0, 3) == "~r~");
    CHECK(multi.find(av::shaper::shapeVisualRtlUtf8("سطر أول")) < nlPos);
    CHECK(multi.find(av::shaper::shapeVisualRtlUtf8("سطر ثاني")) > nlPos);
    CHECK(multi.rfind("~s~") > nlPos);

    // HTML tags <C>...</C> & <FONT ...>...</FONT> preserved cleanly
    const std::string html = av::shaper::shapeVisualRtlUtf8("نص <C>مهم</C> هنا");
    CHECK(html.find("<C>") != std::string::npos);
    CHECK(html.find("</C>") != std::string::npos);
    CHECK(html.find("<C>") < html.find("</C>"));

    // Logical mode preserves tags untouched too
    const std::string logBtn = av::shaper::shapeLogicalUtf8("اضغط ~INPUT_CONTEXT~ للدخول");
    CHECK(logBtn.find("~INPUT_CONTEXT~") != std::string::npos);

    // [P2 #4] Tilde in Arabic prose ("حوالي ~50 متر و ~100 متر") must NOT swallow text between '~' as a RAGE tag!
    const std::string approxVis = av::shaper::shapeVisualRtlUtf8("حوالي ~50 متر و ~100 متر");
    CHECK(approxVis.find("50") != std::string::npos);
    CHECK(approxVis.find("100") != std::string::npos);
    CHECK(approxVis.find(av::shaper::shapeVisualRtlUtf8("متر")) != std::string::npos);
    CHECK(approxVis.find("~50 متر") == std::string::npos);  // Arabic inside was shaped, NOT opaque!
    const std::string approxLog = av::shaper::shapeLogicalUtf8("حوالي ~50 متر و ~100 متر");
    CHECK(approxLog.find(av::shaper::shapeLogicalUtf8("متر")) != std::string::npos);

    // [P3] Lightweight UAX #9 N0 paired-bracket matching: "لعبة GTA (6) الجديدة" keeps "GTA (6)" unmirrored LTR!
    const std::string n0Mixed = av::shaper::shapeVisualRtlUtf8("لعبة GTA (6) الجديدة");
    CHECK(n0Mixed.find("GTA (6)") != std::string::npos);
    CHECK(n0Mixed.find(")6(") == std::string::npos);
    // While pure RTL contextual brackets still mirror cleanly: "تأكيد (100%)"
    const std::string n0Rtl = av::shaper::shapeVisualRtlUtf8("تأكيد (100%)");
    CHECK(n0Rtl.find("(100%)") != std::string::npos);
    CHECK(n0Rtl.find("(100%)") < n0Rtl.find(av::shaper::shapeVisualRtlUtf8("تأكيد")));

    // [P3] Separate ~h~ highlight flag: ~r~~h~خطر~s~ must preserve BOTH ~r~ and ~h~ on shaped "خطر"!
    const std::string redHi = av::shaper::shapeVisualRtlUtf8("انتبه ~r~~h~خطر~s~ أمامك");
    const std::string expectedRedHi = "~r~~h~" + av::shaper::shapeVisualRtlUtf8("خطر") + "~s~";
    CHECK(redHi.find(expectedRedHi) != std::string::npos);
}

// ---- 4. Scaleform GFx::Translator::OnBidirectionalText UTF-16 Helper --------------------------
void testScaleformBidiUtf16() {
    // Pure ASCII fast path
    const uint16_t asciiSrc[] = {'G', 'T', 'A', ' ', '6'};
    uint16_t dst[32]{};
    uint32_t idxMap[32]{};
    bool mirrors[32]{};
    const size_t nAscii = av::shaper::shapeBidiUtf16(asciiSrc, 5, dst, 32, idxMap, mirrors);
    CHECK(nAscii == 5);
    for (size_t i = 0; i < 5; ++i) {
        CHECK(dst[i] == asciiSrc[i] && idxMap[i] == i && !mirrors[i]);
    }

    // [P2 #3] Exact-length Scaleform ABI with 0xFFFF ligature-skip sentinel: "لا Jason (ب)"
    const auto u32 = av::shaper::utf8ToUtf32("لا Jason (ب)");
    std::vector<uint16_t> src16(u32.size());
    for (size_t i = 0; i < u32.size(); ++i) src16[i] = static_cast<uint16_t>(u32[i]);

    const size_t nOut = av::shaper::shapeBidiUtf16(src16.data(), src16.size(), dst, 32, idxMap, mirrors);
    CHECK(nOut == src16.size());  // Exact length preserved via 0xFFFF sentinel!
    bool foundLamAlef = false;
    bool foundLigSkip = false;
    bool foundMirroredOpen = false;
    bool foundMirroredClose = false;
    std::vector<uint8_t> seenIdx(src16.size(), 0);
    std::string extractedAscii;
    for (size_t i = 0; i < nOut; ++i) {
        CHECK(idxMap[i] < src16.size());
        if (idxMap[i] < src16.size()) ++seenIdx[idxMap[i]];
        if (dst[i] == 0xFEFBu) foundLamAlef = true;
        if (dst[i] == 0xFFFFu) {
            foundLigSkip = true;
            CHECK(idxMap[i] == 1u);  // Absorbed Alef at original index 1
            CHECK(!mirrors[i]);
        }
        if (dst[i] == '(' && mirrors[i]) foundMirroredOpen = true;
        if (dst[i] == ')' && mirrors[i]) foundMirroredClose = true;
        if (dst[i] >= 'A' && dst[i] <= 'z') extractedAscii.push_back(static_cast<char>(dst[i]));
    }
    CHECK(foundLamAlef && foundLigSkip);
    CHECK(foundMirroredOpen && foundMirroredClose);
    CHECK(extractedAscii == "Jason");  // Forward LTR preserved!
    for (size_t i = 0; i < seenIdx.size(); ++i) CHECK(seenIdx[i] == 1u);  // Exact bijection!

    // [P2 #3] Lam + Fatha + Alef in UTF-16 preserves exact length 3 and 1:1 indexMap permutation
    const uint16_t lamDiacAlef[3] = {0x0644u, 0x064Eu, 0x0627u};
    const size_t nLda = av::shaper::shapeBidiUtf16(lamDiacAlef, 3, dst, 32, idxMap, mirrors);
    CHECK(nLda == 3);
    CHECK(dst[0] == 0xFEFBu && idxMap[0] == 0u);
    CHECK(dst[1] == 0xFFFFu && idxMap[1] == 2u && !mirrors[1]);
    CHECK(dst[2] == 0x064Eu && idxMap[2] == 1u);

    // [P2 #3] UTF-16 surrogate pair (U+1F334 palm tree = D83C DF34) must stay atomic & forward in RTL!
    const uint16_t surrSrc[] = {0x0645u, 0x0631u, ' ', 0xD83Cu, 0xDF34u, ' ', 0x0628u};
    const size_t nSurr = av::shaper::shapeBidiUtf16(surrSrc, 7, dst, 32, idxMap, mirrors);
    CHECK(nSurr == 7);
    bool foundSurrogateIntact = false;
    for (size_t i = 0; i + 1 < nSurr; ++i) {
        if (dst[i] == 0xD83Cu && dst[i + 1] == 0xDF34u && idxMap[i] == 3u && idxMap[i + 1] == 4u) {
            foundSurrogateIntact = true;
        }
        CHECK(!(dst[i] == 0xDF34u && dst[i + 1] == 0xD83Cu));  // NEVER reversed!
    }
    CHECK(foundSurrogateIntact);

    // Null-safety & dstCap truncation checks
    CHECK(av::shaper::shapeBidiUtf16(nullptr, 5, dst, 32) == 0);
    CHECK(av::shaper::shapeBidiUtf16(src16.data(), 0, dst, 32) == 0);
    CHECK(av::shaper::shapeBidiUtf16(src16.data(), src16.size(), dst, 4, nullptr, nullptr) == 4);
}

// ---- 5. Config, TextPack, SyntheticTextEntry vtable, Binary Cache & AsyncHarvester ------------
void testConfigTextPackAndHarvester() {
    // Config round-trip & shipped ArabicVice.ini parity
    av::Config c;
    CHECK(c.injectFonts);                      // Default ON in v0.2.x+
    CHECK(c.translateSubtitles);               // Default ON in v0.5.0+ (set 0 only if using external HijaziSubs.asi)
    CHECK(!c.dumpAllLoadedTables);             // Strictly opt-in (default 0)
    CHECK(!c.dumpAllGameTables);               // Strictly opt-in (default 0)
    CHECK(c.fullDumpBootDelayMs == 30000ull);  // Post-world-load default in v0.5.0+
    c.translateSubtitles = false;
    c.shapingMode = av::shaper::ShapingMode::Logical;
    c.dumpUntranslated = true;
    c.dumpAllLoadedTables = true;
    c.dumpAllGameTables = true;
    c.fullDumpBootDelayMs = 45000ull;
    c.probeFonts = true;
    c.injectFonts = false;
    c.fontName = "Cairo";
    c.fontPath = "Cairo-Bold.ttf";
    const av::Config rt = av::parseConfigText(av::serializeConfig(c));
    CHECK(rt.enabled && rt.translateMenus && !rt.translateSubtitles);
    CHECK(rt.shapingMode == av::shaper::ShapingMode::Logical);
    CHECK(rt.dumpUntranslated && rt.dumpAllLoadedTables && rt.dumpAllGameTables && rt.probeFonts && !rt.injectFonts);
    CHECK(rt.fullDumpBootDelayMs == 45000ull);
    CHECK(rt.fontName == "Cairo" && rt.fontPath == "Cairo-Bold.ttf");
    // Negative / malformed FullDumpBootDelayMs must be ignored (keep default 30000ms)
    CHECK(av::parseConfigText("FullDumpBootDelayMs = -1\n").fullDumpBootDelayMs == 30000ull);
    CHECK(av::parseConfigText("FullDumpBootDelayMs = 99999999\n").fullDumpBootDelayMs == 600000ull);

    std::ifstream iniIn(avTestSourcePath(L"ArabicVice.ini"), std::ios::binary);
    CHECK(iniIn.good());
    if (iniIn.good()) {
        std::string raw((std::istreambuf_iterator<char>(iniIn)), std::istreambuf_iterator<char>());
        std::string norm;
        for (char ch : raw) if (ch != '\r') norm.push_back(ch);
        CHECK(norm == av::serializeConfig(av::Config{}));
    }

    // JOAAT & key parser checks
    CHECK(av::joaatLower("PM_PANE_SET") == av::joaatLower("pm_pane_set"));
    CHECK(av::joaatLower("PM_PANE_SET") != 0u);
    CHECK(av::parseLabelKeyHash("0x1234ABCD") == 0x1234ABCDu);
    CHECK(av::parseLabelKeyHash("0x0") == 0u);
    CHECK(av::parseLabelKeyHash("PM_PANE_SET") == av::joaatLower("pm_pane_set"));

    // Load starter TSV packs + verify O(1) lookup & exact SyntheticTextEntry vtable[+0x08] contract!
    av::TextPack pack;
    const size_t nL = pack.loadLabelsTsvFile(
        avTestSourcePath(L"data\\arabic_labels_starter.tsv"),
        av::shaper::ShapingMode::VisualRtl, false);
    const size_t nS = pack.loadSubtitlesTsvFile(
        avTestSourcePath(L"data\\arabic_subtitles_starter.tsv"),
        av::shaper::ShapingMode::VisualRtl, false);
    CHECK(nL >= 100);
    CHECK(nS >= 5);
    pack.addLabel(0x4C415251u, "تأكيد الخروج", av::shaper::ShapingMode::VisualRtl);
    pack.addSubtitle("Line one~n~Line two", "سطر أول~n~سطر ثاني", av::shaper::ShapingMode::VisualRtl);
    pack.finalize();
    CHECK(pack.isFinalized() && pack.labelCount() >= 100 && pack.subtitleCount() >= 6);
    CHECK(pack.shapingMode() == av::shaper::ShapingMode::VisualRtl);

    const av::SyntheticTextEntry* ent = pack.findLabelEntry(av::joaatLower("PM_PANE_SET"));
    CHECK(ent != nullptr);
    if (ent) {
        CHECK(ent->vtable == av::syntheticTextEntryVtable());
        CHECK(ent->utf8Text != nullptr);
        CHECK(std::string(ent->utf8Text) == av::shaper::shapeVisualRtlUtf8("الإعدادات"));

        // Exercise exact GTA VI 1.0.2.1 words_of call pattern: vtable[1](ent, 0, record) -> record+0x18
        using GetRecFn = uint8_t(__fastcall*)(const av::SyntheticTextEntry*, uint32_t, uint8_t*);
        using StubFn   = uint64_t(__fastcall*)(const void*, uint64_t, uint64_t, uint64_t);
        alignas(16) uint8_t record[64]{};
        auto fn = reinterpret_cast<GetRecFn>(ent->vtable[1]);
        CHECK(fn(ent, 0u, record) == 1u);
        const char* outStr = *reinterpret_cast<const char* const*>(record + 0x18);
        CHECK(outStr == ent->utf8Text);

        // Verify all other vtable slots return 0 cleanly
        for (int s = 0; s < 16; ++s) {
            if (s == 1) continue;
            auto stFn = reinterpret_cast<StubFn>(ent->vtable[s]);
            CHECK(stFn(ent, 0, 0, 0) == 0u);
        }
    }
    CHECK(pack.findLabelEntry(0xDEADC0DEu) == nullptr);
    CHECK(pack.findLabelText(0x4C415251u) != nullptr);

    // Verify ALL 19 live-harvested GTA VI 1.0.2.1 hashes + Player resolve cleanly in Golden Mix pack!
    const uint32_t harvested19[19] = {
        0x6A1A3EEAu, 0x845E12D7u, 0x96BA70B8u, 0xC4BB521Eu, 0x96D83706u,
        0x77EA6CC1u, 0x9CF5EFF4u, 0x2A254ADEu, 0x1BED45EDu, 0xD7D5DB3Du,
        0x5F4441E7u, 0x4E59D357u, 0xBCA5CAC3u, 0xAF12FEDFu, 0x52F60F96u,
        0x85D37A2Bu, 0xFDE70B12u, 0xA6004D76u, 0xAB436933u,
    };
    for (uint32_t h : harvested19) {
        CHECK(pack.findLabelText(h) != nullptr);
    }
    CHECK(std::string(pack.findLabelText(0x52F60F96u)) == av::shaper::shapeVisualRtlUtf8("اختيار الحساب"));
    CHECK(std::string(pack.findLabelText(0x85D37A2Bu)) == av::shaper::shapeVisualRtlUtf8("السرد الصوتي (إيقاف)"));
    CHECK(std::string(pack.findLabelText(0x1BED45EDu)) == av::shaper::shapeVisualRtlUtf8("ميل/س"));
    CHECK(std::string(pack.findLabelText(0xFDE70B12u)) == "Y");
    CHECK(std::string(pack.findLabelText(0xAB436933u)) == "A");
    CHECK(pack.findLabelText(av::joaatLower("Player")) != nullptr);
    CHECK(std::string(pack.findLabelText(av::joaatLower("Player"))) == av::shaper::shapeVisualRtlUtf8("اللاعب"));

    // [P2 #2] Subtitle exact & VisualRtl speaker positioning (single-line AND multi-line!)
    char subBuf[512]{};
    CHECK(pack.formatSubtitleMatch("Hold on!", subBuf, sizeof(subBuf)));
    CHECK(std::string(subBuf) == av::shaper::shapeVisualRtlUtf8("استنى شوي!"));
    CHECK(pack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Hold on!", subBuf, sizeof(subBuf)));
    const std::string expVisSpeakerSingle =
        av::shaper::shapeVisualRtlUtf8("استنى شوي!") + " ~HC_0xFFAA00~:" +
        av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~";
    CHECK(std::string(subBuf) == expVisSpeakerSingle);

    CHECK(pack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Line one~n~Line two", subBuf, sizeof(subBuf)));
    const std::string expVisSpeakerMulti =
        av::shaper::shapeVisualRtlUtf8("سطر أول") + " ~HC_0xFFAA00~:" +
        av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~~n~" +
        av::shaper::shapeVisualRtlUtf8("سطر ثاني");
    CHECK(std::string(subBuf) == expVisSpeakerMulti);
    CHECK(!pack.formatSubtitleMatch("Unknown line not in pack", subBuf, sizeof(subBuf)));

    // [P2 #2] Logical mode speaker positioning & ShapingMode persistence across binary pack round-trip
    av::TextPack logicalPack;
    logicalPack.setShapingMode(av::shaper::ShapingMode::Logical);
    logicalPack.addSpeakerName("Jason", "جيسون");
    logicalPack.addSubtitle("Hold on!", "انتظر لحظة!", av::shaper::ShapingMode::Logical);
    logicalPack.finalize();
    CHECK(logicalPack.shapingMode() == av::shaper::ShapingMode::Logical);
    CHECK(logicalPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Hold on!", subBuf, sizeof(subBuf)));
    const std::string expLogSpeaker =
        "~HC_0xFFAA00~" + av::shaper::shapeLogicalUtf8("جيسون") + ":~s~ " +
        av::shaper::shapeLogicalUtf8("انتظر لحظة!");
    CHECK(std::string(subBuf) == expLogSpeaker);

    // [P3] UTF-8-safe truncation when dstCap cuts inside multibyte Arabic Presentation Forms
    for (size_t cap = 2; cap <= 24; ++cap) {
        char tiny[32]{};
        (void)pack.formatSubtitleMatch("Hold on!", tiny, cap);
        const std::string s(tiny);
        CHECK(s.size() < cap);
        CHECK(av::shaper::utf32ToUtf8(av::shaper::utf8ToUtf32(s)) == s);  // Strictly valid UTF-8, zero split codepoints!
    }

    // Compact binary pack round-trip (both VisualRtl & Logical) + corrupt rejection
    const std::wstring binPath = avTestTempPath(L"av_test_pack.bin");
    DeleteFileW(binPath.c_str());
    CHECK(pack.saveBinary(binPath));
    av::TextPack loaded;
    CHECK(loaded.loadBinary(binPath));
    CHECK(loaded.shapingMode() == av::shaper::ShapingMode::VisualRtl);
    CHECK(loaded.labelCount() == pack.labelCount() && loaded.subtitleCount() == pack.subtitleCount());
    CHECK(loaded.findLabelText(av::joaatLower("PM_PANE_SET")) != nullptr);
    CHECK(std::string(loaded.findLabelText(av::joaatLower("PM_PANE_SET"))) ==
          std::string(pack.findLabelText(av::joaatLower("PM_PANE_SET"))));
    CHECK(loaded.findSubtitleExact("Hold on!") != nullptr);
    DeleteFileW(binPath.c_str());

    const std::wstring logBinPath = avTestTempPath(L"av_test_pack_logical.bin");
    DeleteFileW(logBinPath.c_str());
    CHECK(logicalPack.saveBinary(logBinPath));
    av::TextPack loadedLog;
    CHECK(loadedLog.loadBinary(logBinPath));
    CHECK(loadedLog.shapingMode() == av::shaper::ShapingMode::Logical);
    CHECK(loadedLog.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Hold on!", subBuf, sizeof(subBuf)));
    CHECK(std::string(subBuf) == expLogSpeaker);
    DeleteFileW(logBinPath.c_str());

    const std::wstring badBinPath = avTestTempPath(L"av_bad_pack.bin");
    {
        std::ofstream badOut(badBinPath, std::ios::binary | std::ios::trunc);
        badOut << "BAD!";
    }
    av::TextPack badPack;
    CHECK(!badPack.loadBinary(badBinPath));
    DeleteFileW(badBinPath.c_str());

    // AsyncHarvester: deduplication + high-burst non-blocking push + clean flush
    const std::wstring harvLabels = avTestTempPath(L"av_test_harv_labels.tsv");
    const std::wstring harvSubs   = avTestTempPath(L"av_test_harv_subs.tsv");
    DeleteFileW(harvLabels.c_str());
    DeleteFileW(harvSubs.c_str());
    {
        av::AsyncHarvester harv;
        CHECK(harv.start(harvLabels, harvSubs));
        CHECK(harv.tryPush(av::AsyncHarvester::Kind::Label, 0x11223344u, "Settings\tTab\nLine"));
        CHECK(harv.tryPush(av::AsyncHarvester::Kind::Label, 0x11223344u, "Settings duplicate"));
        CHECK(harv.tryPush(av::AsyncHarvester::Kind::Label, 0x55667788u, "Resume"));
        CHECK(harv.tryPush(av::AsyncHarvester::Kind::Subtitle, av::fnv1a64("Hello Leonida"), "Hello Leonida"));
        // Burst flood (5000 pushes across 4096-slot ring) must NEVER deadlock/block!
        for (uint32_t i = 0; i < 5000; ++i) {
            (void)harv.tryPush(av::AsyncHarvester::Kind::Label, 0xA0000000u + (i % 8u), "Burst");
        }
        harv.stop(false);
        CHECK(harv.writtenCount() >= 3 && harv.writtenCount() <= 11);
    }
    {
        std::ifstream lf(harvLabels, std::ios::binary);
        std::ostringstream ss;
        ss << lf.rdbuf();
        const std::string content = ss.str();
        CHECK(content.find("0x11223344\tSettings Tab Line") != std::string::npos);
        CHECK(content.find("0x55667788\tResume") != std::string::npos);
        // Verify 0x11223344 was deduplicated (appears only once)
        const size_t firstPos = content.find("0x11223344");
        CHECK(content.find("0x11223344", firstPos + 1) == std::string::npos);
    }
    DeleteFileW(harvLabels.c_str());
    DeleteFileW(harvSubs.c_str());

    // [P1 #2] Multi-threaded concurrent tryPush() + stop(false) drain stress test (zero UAF)
    for (int iter = 0; iter < 4; ++iter) {
        av::AsyncHarvester raceHarv;
        CHECK(raceHarv.start(harvLabels, harvSubs));
        std::atomic<bool> stopProducers{false};
        auto producer = [&](uint32_t seed) {
            uint32_t k = 0;
            while (!stopProducers.load(std::memory_order_relaxed)) {
                (void)raceHarv.tryPush(av::AsyncHarvester::Kind::Label,
                                       0xB0000000u + seed * 1000u + (k++ & 63u), "ConcurrentPush");
            }
        };
        std::thread t1(producer, 1u);
        std::thread t2(producer, 2u);
        Sleep(2);
        raceHarv.stop(false);  // Must drain in-flight tryPush() callers cleanly before freeing slots_!
        stopProducers.store(true, std::memory_order_relaxed);
        t1.join();
        t2.join();
        CHECK(!raceHarv.tryPush(av::AsyncHarvester::Kind::Label, 0x1234u, "AfterStop"));
    }
    DeleteFileW(harvLabels.c_str());
    DeleteFileW(harvSubs.c_str());
}

// ---- 6. Win32 GDI TrueType Arabic Glyph Outline Extractor -------------------------------------
void testGdiArabicFontExtraction() {
    av::font::ArabicGlyphTable table;
    CHECK(table.loadFromSystemOrFile(L"", L"Tahoma", 1024, true));
    CHECK(!table.resolvedFamily().empty());
    CHECK(table.ascent() > 0.0f);
    CHECK(table.glyphCount() >= 170);
    CHECK(table.nonEmptyCount() >= 155);

    // Verify ALL Presentation Forms-B letter & Lam-Alef codepoints (U+FE80..U+FEFC) extract real contours!
    int presBValid = 0;
    for (uint32_t cp = 0xFE80u; cp <= 0xFEFCu; ++cp) {
        const av::font::GlyphOutline* g = table.findGlyph(cp);
        CHECK(g != nullptr);
        if (!g) continue;
        CHECK(g->glyphIndex != 0xFFFFu);
        CHECK(g->hasGeometry());
        CHECK(g->advanceX > 0.0f);
        CHECK(std::isfinite(g->bboxMinX) && std::isfinite(g->bboxMaxX) && g->bboxMaxX > g->bboxMinX);
        CHECK(std::isfinite(g->bboxMinY) && std::isfinite(g->bboxMaxY) && g->bboxMaxY > g->bboxMinY);
        ++presBValid;
    }
    CHECK(presBValid == 125);  // 0xFE80..0xFEFC inclusive = 125 codepoints (all letters + all 4 Lam-Alef forms!)

    // Also verify base Arabic punctuation & digits (، ؛ ؟ ٠..٩)
    for (uint32_t cp : {0x060Cu, 0x061Bu, 0x061Fu, 0x0660u, 0x0665u, 0x0669u}) {
        const av::font::GlyphOutline* g = table.findGlyph(cp);
        CHECK(g != nullptr && g->hasGeometry() && g->advanceX > 0.0f);
    }

    // Verify Arial fallback also succeeds cleanly
    av::font::ArabicGlyphTable arialTbl;
    CHECK(arialTbl.loadFromSystemOrFile(L"", L"Arial", 1024, true));
    CHECK(arialTbl.nonEmptyCount() >= 155);
}

// ---- 7. Read-Only Binary Verification Against game_scarlett_master.exe (1.0.2.1) --------------
void testGameBinaryProloguesReadOnly() {
    wchar_t gameExeEnv[MAX_PATH]{};
    const DWORD gameExeLen = GetEnvironmentVariableW(L"AV_TEST_GAME_EXE", gameExeEnv, MAX_PATH);
    if (gameExeLen == 0 || gameExeLen >= MAX_PATH) return;
    std::ifstream exe(gameExeEnv, std::ios::binary);
    if (!exe) return;

    IMAGE_DOS_HEADER dos{};
    exe.read(reinterpret_cast<char*>(&dos), sizeof(dos));
    CHECK(dos.e_magic == IMAGE_DOS_SIGNATURE);

    exe.seekg(dos.e_lfanew, std::ios::beg);
    IMAGE_NT_HEADERS64 nt{};
    exe.read(reinterpret_cast<char*>(&nt), sizeof(nt));
    CHECK(nt.Signature == IMAGE_NT_SIGNATURE);
    CHECK(nt.FileHeader.TimeDateStamp == av::kExpectedTimeStamp);
    CHECK(nt.OptionalHeader.SizeOfImage == av::kExpectedImageSize);

    std::vector<IMAGE_SECTION_HEADER> secs(nt.FileHeader.NumberOfSections);
    exe.seekg(dos.e_lfanew + 24 + nt.FileHeader.SizeOfOptionalHeader, std::ios::beg);
    exe.read(reinterpret_cast<char*>(secs.data()),
             static_cast<std::streamsize>(secs.size() * sizeof(IMAGE_SECTION_HEADER)));

    auto readRva = [&](uint64_t rva, uint8_t* dst, size_t n) -> bool {
        for (const auto& s : secs) {
            const uint64_t va = s.VirtualAddress;
            const uint64_t vsz = s.Misc.VirtualSize;
            if (rva >= va && rva + n <= va + vsz) {
                exe.seekg(static_cast<std::streamoff>(s.PointerToRawData + (rva - va)), std::ios::beg);
                exe.read(reinterpret_cast<char*>(dst), static_cast<std::streamsize>(n));
                return exe.good();
            }
        }
        return false;
    };

    uint8_t buf[24]{};
    CHECK(readRva(av::kRvaFindEntry, buf, sizeof(av::hooks::kPrologueFindEntry)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueFindEntry, sizeof(av::hooks::kPrologueFindEntry)) == 0);

    CHECK(readRva(av::kRvaTableHandleAssign, buf, sizeof(av::hooks::kPrologueTableHandleAssign)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueTableHandleAssign, sizeof(av::hooks::kPrologueTableHandleAssign)) == 0);

    CHECK(readRva(av::kRvaTableHandleRelease, buf, sizeof(av::hooks::kPrologueTableHandleRelease)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueTableHandleRelease, sizeof(av::hooks::kPrologueTableHandleRelease)) == 0);

    CHECK(readRva(av::kRvaResolveSubstitution, buf, sizeof(av::hooks::kPrologueResolveSubstitution)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueResolveSubstitution, sizeof(av::hooks::kPrologueResolveSubstitution)) == 0);

    CHECK(readRva(av::kRvaSubtitleCtor, buf, sizeof(av::hooks::kPrologueSubtitleCtor)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueSubtitleCtor, sizeof(av::hooks::kPrologueSubtitleCtor)) == 0);

    CHECK(readRva(av::kRvaScaleformLoadFt, buf, sizeof(av::hooks::kPrologueScaleformLoadFont)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueScaleformLoadFont, sizeof(av::hooks::kPrologueScaleformLoadFont)) == 0);

    CHECK(readRva(av::kRvaFontLibFindFont, buf, sizeof(av::hooks::kPrologueFontLibFindFont)));
    CHECK(std::memcmp(buf, av::hooks::kPrologueFontLibFindFont, sizeof(av::hooks::kPrologueFontLibFindFont)) == 0);

    // Verify Phase-1 Scaleform runtime helper signatures in game_scarlett_master.exe (1.0.2.1)
    CHECK(readRva(av::kRvaSfAddRef, buf, sizeof(av::sf::kSigSfAddRef)));
    CHECK(std::memcmp(buf, av::sf::kSigSfAddRef, sizeof(av::sf::kSigSfAddRef)) == 0);

    CHECK(readRva(av::kRvaSfRelease, buf, sizeof(av::sf::kSigSfRelease)));
    CHECK(std::memcmp(buf, av::sf::kSigSfRelease, sizeof(av::sf::kSigSfRelease)) == 0);

    CHECK(readRva(av::kRvaSfUnregisterFontCache, buf, sizeof(av::sf::kSigSfUnregisterFontCache)));
    CHECK(std::memcmp(buf, av::sf::kSigSfUnregisterFontCache, sizeof(av::sf::kSigSfUnregisterFontCache)) == 0);

    // Verify Phase-3 CStreaming / TextDB helper signatures in game_scarlett_master.exe (1.0.2.1)
    CHECK(readRva(av::kRvaResolveStrIndex, buf, sizeof(av::dumper::kSigResolveStrIndex)));
    CHECK(std::memcmp(buf, av::dumper::kSigResolveStrIndex, sizeof(av::dumper::kSigResolveStrIndex)) == 0);

    CHECK(readRva(av::kRvaStrRequestRequest, buf, sizeof(av::dumper::kSigStrRequest)));
    CHECK(std::memcmp(buf, av::dumper::kSigStrRequest, sizeof(av::dumper::kSigStrRequest)) == 0);

    CHECK(readRva(av::kRvaStrRequestHasLoaded, buf, sizeof(av::dumper::kSigStrHasLoaded)));
    CHECK(std::memcmp(buf, av::dumper::kSigStrHasLoaded, sizeof(av::dumper::kSigStrHasLoaded)) == 0);

    CHECK(readRva(av::kRvaStrRequestRelease, buf, sizeof(av::dumper::kSigStrRelease)));
    CHECK(std::memcmp(buf, av::dumper::kSigStrRelease, sizeof(av::dumper::kSigStrRelease)) == 0);

    CHECK(readRva(av::kRvaGetSlotObject, buf, sizeof(av::dumper::kSigGetSlotObject)));
    CHECK(std::memcmp(buf, av::dumper::kSigGetSlotObject, sizeof(av::dumper::kSigGetSlotObject)) == 0);

    // [P2 #1] SEH PE validator rejects bogus/unmapped/incomplete-mapping buffers safely without crashing
    CHECK(!av::hooks::matchGamePe1021(nullptr));
    CHECK(!av::hooks::matchGamePe1021(reinterpret_cast<const uint8_t*>(0x1234u)));
    CHECK(!av::hooks::matchGamePe1021(reinterpret_cast<const uint8_t*>(UINTPTR_MAX - 16u)));
    std::vector<uint8_t> fakePe(4096, 0);
    auto* fdos = reinterpret_cast<IMAGE_DOS_HEADER*>(fakePe.data());
    fdos->e_magic = IMAGE_DOS_SIGNATURE;
    fdos->e_lfanew = 0x80;
    auto* fnt = reinterpret_cast<IMAGE_NT_HEADERS64*>(fakePe.data() + 0x80);
    fnt->Signature = IMAGE_NT_SIGNATURE;
    fnt->FileHeader.TimeDateStamp = av::kExpectedTimeStamp;
    fnt->OptionalHeader.Magic = IMAGE_NT_OPTIONAL_HDR64_MAGIC;
    fnt->OptionalHeader.SizeOfImage = av::kExpectedImageSize;
    // Headers match, but .text at +kRvaFindEntry is NOT mapped -> must return false!
    CHECK(!av::hooks::matchGamePe1021(fakePe.data()));
}

// ---- 8. DllMain Pre-Thread Pinning & LoadLibrary/FreeLibrary Smoke Test -----------------------
void testDllLoadFreePinnedSmoke() {
    wchar_t exePath[MAX_PATH]{};
    const DWORD len = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    CHECK(len > 0 && len < MAX_PATH);
    std::wstring dir(exePath, len);
    const size_t slash = dir.find_last_of(L"\\/");
    dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);

    const std::wstring dllPath = dir + L"ArabicVice.dll";
    if (GetFileAttributesW(dllPath.c_str()) == INVALID_FILE_ATTRIBUTES) {
        return;  // Only runs when ArabicVice.dll is present alongside av_tests.exe
    }

    const std::wstring dataDir = dir + L"ArabicVice\\";
    const std::wstring iniPath = dataDir + L"ArabicVice.ini";
    const std::wstring logPath = dataDir + L"ArabicVice.log";
    CreateDirectoryW(dataDir.c_str(), nullptr);
    {
        av::Config offCfg{};
        offCfg.enabled = false;
        CHECK(av::saveConfigFileAtomic(iniPath, offCfg));
    }

    HMODULE hMod = LoadLibraryW(dllPath.c_str());
    CHECK(hMod != nullptr);
    if (hMod) {
        using WaitReadyFn = BOOL (WINAPI*)(DWORD);
        const auto waitReady = reinterpret_cast<WaitReadyFn>(GetProcAddress(hMod, "ArabicVice_WaitReady"));
        CHECK(waitReady != nullptr);
        if (waitReady) {
            CHECK(waitReady(5000u) != FALSE);
        }
        CHECK(FreeLibrary(hMod) != FALSE);
        // Because DllMain pinned ArabicVice.dll BEFORE CreateThread, FreeLibrary must NOT unmap it!
        CHECK(GetModuleHandleW(dllPath.c_str()) == hMod);
    }

    // Verify bootWatcherThread ran, logged disabled stand-down, and closed ArabicVice.log cleanly.
    {
        std::ifstream lf(logPath, std::ios::binary);
        CHECK(lf.good());
        if (lf.good()) {
            std::ostringstream ss;
            ss << lf.rdbuf();
            const std::string logText = ss.str();
            CHECK(logText.find("Started ArabicVice") != std::string::npos);
            CHECK(logText.find("Disabled in ArabicVice.ini") != std::string::npos);
        }
    }
    CHECK(DeleteFileW(logPath.c_str()) != FALSE);
    CHECK(DeleteFileW(iniPath.c_str()) != FALSE);
    RemoveDirectoryW(dataDir.c_str());
}

// ---- 9. Phase-1 Scaleform Composite Render::Font Injector & ShapeDataInterface Tests ----------
namespace sf_mock {

struct MockState {
    int   addRefCalls        = 0;
    int   releaseCalls       = 0;
    int   unregisterCalls    = 0;
    void* lastUnregisterPtr  = nullptr;
    bool  innerDestroyed     = false;
    bool  unregBeforeInner   = false;
    int   setTexDataCalls    = 0;
};

MockState g_mock{};
int g_dummyTexGlyph = 0x54455831;

struct MockInnerFont {
    av::sf::SfRenderFontBase base{};
    const char* name       = "gta_art_deco_condensed_heavy";
    unsigned    shapeCount = 26u;
};

struct MockFontResource {
    uint64_t                   header[3]{};  // +0x00..+0x17
    av::sf::SfRenderFontBase*  pFont = nullptr;  // +0x18 (verified GTA VI 1.0.2.1 offset)
    uint64_t                   tail[4]{};    // +0x20..+0x3F
};
static_assert(sizeof(MockFontResource) == 0x40);
static_assert(offsetof(MockFontResource, pFont) == 0x18);

void* __fastcall mDtor(MockInnerFont* self, unsigned flags) {
    g_mock.innerDestroyed = true;
    if (flags & 1u) delete self;
    return self;
}
const char* __fastcall mGetName(const MockInnerFont* self) { return self->name; }
int __fastcall mGetGlyphIndex(const MockInnerFont*, uint16_t code) {
    if (code >= 'A' && code <= 'Z') return static_cast<int>(code - 'A' + 1);
    return -1;
}
float __fastcall mGetAdvance(const MockInnerFont*, unsigned gIdx) { return 420.0f + static_cast<float>(gIdx); }
float __fastcall mGetKerning(const MockInnerFont*, unsigned a, unsigned b) { return (a == 'A' && b == 'V') ? -45.0f : 0.0f; }
float __fastcall mGetWidth(const MockInnerFont*, unsigned) { return 400.0f; }
float __fastcall mGetHeight(const MockInnerFont*, unsigned) { return 700.0f; }
av::sf::SfRectF* __fastcall mGetBounds(const MockInnerFont*, unsigned, av::sf::SfRectF* r) {
    *r = {10.0f, -700.0f, 410.0f, 0.0f};
    return r;
}
bool __fastcall mFalseHint(const MockInnerFont*, unsigned, unsigned) { return false; }
const void* __fastcall mGetTexGlyph(const MockInnerFont*, unsigned gIdx) { return (gIdx == 1u) ? &g_dummyTexGlyph : nullptr; }
void* __fastcall mGetTexData(const MockInnerFont*) { return &g_dummyTexGlyph; }
void __fastcall mSetTexData(MockInnerFont*, void*) { ++g_mock.setTexDataCalls; }
float __fastcall mGetTexMaxH(const MockInnerFont*) { return 64.0f; }
const void* __fastcall mGetPermShape(const MockInnerFont*, unsigned) { return nullptr; }
bool __fastcall mGetTempShape(const MockInnerFont*, unsigned, unsigned, void*) { return false; }
bool __fastcall mGetRaster(const MockInnerFont*, unsigned, unsigned, void*) { return false; }
int __fastcall mGetCharVal(const MockInnerFont*, unsigned gIdx) { return static_cast<int>('A' + gIdx - 1); }
unsigned __fastcall mGetShapeCount(const MockInnerFont* self) { return self->shapeCount; }
bool __fastcall mHasGlyphs(const MockInnerFont*) { return true; }
void* __fastcall mGetCharRanges(const MockInnerFont*, void* outSret) {
    if (outSret) *reinterpret_cast<uint64_t*>(outSret) = 0x52414E4745533031ull;
    return outSret;
}
float __fastcall mNomW(const MockInnerFont*) { return 512.0f; }
float __fastcall mNomH(const MockInnerFont*) { return 1024.0f; }

const void* const kMockInnerVtbl[23] = {
    reinterpret_cast<const void*>(&mDtor),
    reinterpret_cast<const void*>(&mGetName),
    reinterpret_cast<const void*>(&mGetGlyphIndex),
    reinterpret_cast<const void*>(&mGetAdvance),
    reinterpret_cast<const void*>(&mGetKerning),
    reinterpret_cast<const void*>(&mGetWidth),
    reinterpret_cast<const void*>(&mGetHeight),
    reinterpret_cast<const void*>(&mGetBounds),
    reinterpret_cast<const void*>(&mFalseHint),
    reinterpret_cast<const void*>(&mFalseHint),
    reinterpret_cast<const void*>(&mGetTexGlyph),
    reinterpret_cast<const void*>(&mGetTexData),
    reinterpret_cast<const void*>(&mSetTexData),
    reinterpret_cast<const void*>(&mGetTexMaxH),
    reinterpret_cast<const void*>(&mGetPermShape),
    reinterpret_cast<const void*>(&mGetTempShape),
    reinterpret_cast<const void*>(&mGetRaster),
    reinterpret_cast<const void*>(&mGetCharVal),
    reinterpret_cast<const void*>(&mGetShapeCount),
    reinterpret_cast<const void*>(&mHasGlyphs),
    reinterpret_cast<const void*>(&mGetCharRanges),
    reinterpret_cast<const void*>(&mNomW),
    reinterpret_cast<const void*>(&mNomH),
};

void __fastcall mockAddRef(void* obj) {
    ++g_mock.addRefCalls;
    auto* f = static_cast<av::sf::SfRenderFontBase*>(obj);
    InterlockedIncrement(&f->refCount);
}

void __fastcall mockRelease(void* obj) {
    ++g_mock.releaseCalls;
    auto* f = static_cast<av::sf::SfRenderFontBase*>(obj);
    if (InterlockedDecrement(&f->refCount) == 0) {
        using DtorFn = void*(__fastcall*)(void*, unsigned);
        reinterpret_cast<DtorFn>(f->vtable[0])(f, 1u);
    }
}

void __fastcall mockUnregisterCache(void* fontPlus28) {
    ++g_mock.unregisterCalls;
    g_mock.lastUnregisterPtr = fontPlus28;
    if (!g_mock.innerDestroyed) g_mock.unregBeforeInner = true;
}

}  // namespace sf_mock

void testScaleformCompositeFontInjector() {
    // Compile-time ABI assertions matching GTA VI 1.0.2.1 Scaleform 4.x
    static_assert(sizeof(av::sf::SfRectF) == 0x10);
    static_assert(sizeof(av::sf::SfShapePosInfo) == 0x38);
    static_assert(sizeof(av::sf::SfRenderFontBase) == 0x38);
    static_assert(sizeof(av::sf::ArabicGlyphShape) == 0x20);
    static_assert(offsetof(av::sf::SfRenderFontBase, refCount) == 0x08);
    static_assert(offsetof(av::sf::SfRenderFontBase, ascent) == 0x10);
    static_assert(offsetof(av::sf::SfRenderFontBase, pCacheMgr) == 0x28);
    static_assert(offsetof(av::sf::SfRenderFontBase, pCacheHandle) == 0x30);
    static_assert(offsetof(av::sf::ArabicCompositeFont, inner) == 0x38);

    av::font::ArabicGlyphTable gdiTbl;
    CHECK(gdiTbl.loadFromSystemOrFile(L"", L"Tahoma", 1024, true));
    av::sf::ArabicFontBankCache cache;
    CHECK(cache.init(&gdiTbl));
    CHECK(cache.isReady());

    sf_mock::g_mock = sf_mock::MockState{};
    av::sf::SfFontRuntimeFns rt{};
    rt.addRef          = &sf_mock::mockAddRef;
    rt.release         = &sf_mock::mockRelease;
    rt.unregisterCache = &sf_mock::mockUnregisterCache;

    auto* inner = new sf_mock::MockInnerFont();
    inner->base.vtable       = sf_mock::kMockInnerVtbl;
    inner->base.refCount     = 1L;
    inner->base.ascent       = 820.0f;
    inner->base.descent      = 204.0f;
    inner->base.leading      = 40.0f;
    inner->base.flags        = 0x0Au;
    inner->base.caseTops     = 0x02BC0200u;
    inner->base.pCacheMgr    = reinterpret_cast<void*>(uintptr_t{0x12345678u});
    inner->base.pCacheHandle = reinterpret_cast<void*>(uintptr_t{0x87654321u});

    sf_mock::MockFontResource fontRes{};
    fontRes.pFont = &inner->base;

    // 1. Wrap once and check copied metrics + freshly cleared cache pointers + balanced refcounts
    const av::sf::WrapResult w1 = av::sf::wrapFontResource(&fontRes, rt, cache);
    CHECK(w1.status == av::sf::WrapStatus::Wrapped);
    CHECK(w1.innerAscent == 820.0f);
    CHECK(w1.appliedScale >= 0.70f && w1.appliedScale <= 1.25f);
    CHECK(w1.glyphCount >= 170);
    CHECK(fontRes.pFont != &inner->base);
    CHECK(fontRes.pFont->vtable == av::sf::arabicCompositeFontVtable());
    CHECK(fontRes.pFont->refCount == 1L);
    CHECK(fontRes.pFont->ascent == 820.0f && fontRes.pFont->descent == 204.0f && fontRes.pFont->leading == 40.0f);
    CHECK(fontRes.pFont->flags == 0x0Au && fontRes.pFont->caseTops == 0x02BC0200u);
    CHECK(fontRes.pFont->pCacheMgr == nullptr && fontRes.pFont->pCacheHandle == nullptr);
    CHECK(inner->base.refCount == 1L);  // +1 by wrapper, -1 FontResource old ref

    // 2. Idempotency: second call returns AlreadyWrapped with zero pointer/refcount changes
    av::sf::SfRenderFontBase* wrappedPtr = fontRes.pFont;
    const av::sf::WrapResult w2 = av::sf::wrapFontResource(&fontRes, rt, cache);
    CHECK(w2.status == av::sf::WrapStatus::AlreadyWrapped);
    CHECK(fontRes.pFont == wrappedPtr);
    CHECK(inner->base.refCount == 1L);

    // 3. Exercise all key Render::Font vtable slots for both Latin (delegated) & Arabic (synthetic)
    auto vtbl = wrappedPtr->vtable;
    using GetNameFn    = const char*(__fastcall*)(const void*);
    using GetGIdxFn    = int(__fastcall*)(const void*, uint16_t);
    using GetAdvFn     = float(__fastcall*)(const void*, unsigned);
    using GetKernFn    = float(__fastcall*)(const void*, unsigned, unsigned);
    using GetDimFn     = float(__fastcall*)(const void*, unsigned);
    using GetBoundsFn  = av::sf::SfRectF*(__fastcall*)(const void*, unsigned, av::sf::SfRectF*);
    using IsHintFn     = bool(__fastcall*)(const void*, unsigned, unsigned);
    using GetTexFn     = const void*(__fastcall*)(const void*, unsigned);
    using GetPermFn    = const void*(__fastcall*)(const void*, unsigned);
    using GetCharFn    = int(__fastcall*)(const void*, unsigned);
    using HasGlyphsFn  = bool(__fastcall*)(const void*);
    using GetRangesFn  = void*(__fastcall*)(const void*, void*);
    using GetNomFn     = float(__fastcall*)(const void*);

    CHECK(std::strcmp(reinterpret_cast<GetNameFn>(vtbl[1])(wrappedPtr), "gta_art_deco_condensed_heavy") == 0);
    CHECK(reinterpret_cast<HasGlyphsFn>(vtbl[19])(wrappedPtr));
    CHECK(reinterpret_cast<GetNomFn>(vtbl[21])(wrappedPtr) == 512.0f);
    CHECK(reinterpret_cast<GetNomFn>(vtbl[22])(wrappedPtr) == 1024.0f);

    uint64_t sretSlot = 0u;
    CHECK(reinterpret_cast<GetRangesFn>(vtbl[20])(wrappedPtr, &sretSlot) == &sretSlot);
    CHECK(sretSlot == 0x52414E4745533031ull);

    // Latin 'A' delegates completely untouched (including texture glyph & kerning!)
    const int idxA = reinterpret_cast<GetGIdxFn>(vtbl[2])(wrappedPtr, 'A');
    CHECK(idxA == 1);
    CHECK(reinterpret_cast<GetTexFn>(vtbl[10])(wrappedPtr, static_cast<unsigned>(idxA)) == &sf_mock::g_dummyTexGlyph);
    CHECK(reinterpret_cast<GetAdvFn>(vtbl[3])(wrappedPtr, static_cast<unsigned>(idxA)) == 421.0f);
    CHECK(reinterpret_cast<GetKernFn>(vtbl[4])(wrappedPtr, 'A', 'V') == -45.0f);

    // Arabic glyphs (Presentation Forms-B Lam-Alef, Alef, Meem, Arabic comma, Arabic-Indic digit 5)
    for (uint16_t cp : {uint16_t{0xFEFBu}, uint16_t{0xFE8Du}, uint16_t{0xFEE3u}, uint16_t{0x060Cu}, uint16_t{0x0665u}}) {
        const int gIdx = reinterpret_cast<GetGIdxFn>(vtbl[2])(wrappedPtr, cp);
        CHECK(gIdx >= static_cast<int>(av::sf::kArabicGlyphBase) && gIdx < 0xFFFF);
        const unsigned ug = static_cast<unsigned>(gIdx);
        CHECK(reinterpret_cast<GetAdvFn>(vtbl[3])(wrappedPtr, ug) > 0.0f);
        CHECK(reinterpret_cast<GetKernFn>(vtbl[4])(wrappedPtr, cp, 0xFE8Du) == 0.0f);
        CHECK(reinterpret_cast<GetDimFn>(vtbl[5])(wrappedPtr, ug) > 0.0f);
        CHECK(reinterpret_cast<GetDimFn>(vtbl[6])(wrappedPtr, ug) > 0.0f);
        av::sf::SfRectF rc{};
        CHECK(reinterpret_cast<GetBoundsFn>(vtbl[7])(wrappedPtr, ug, &rc) == &rc);
        CHECK(std::isfinite(rc.x1) && std::isfinite(rc.y1) && std::isfinite(rc.x2) && std::isfinite(rc.y2));
        CHECK(rc.x2 > rc.x1 && rc.y2 > rc.y1 && rc.y1 < 0.0f);  // Y-down 1024-EM!
        CHECK(!reinterpret_cast<IsHintFn>(vtbl[8])(wrappedPtr, ug, 16u));
        CHECK(!reinterpret_cast<IsHintFn>(vtbl[9])(wrappedPtr, ug, 16u));
        CHECK(reinterpret_cast<GetTexFn>(vtbl[10])(wrappedPtr, ug) == nullptr);  // Must fall through to slot 14!
        CHECK(reinterpret_cast<GetCharFn>(vtbl[17])(wrappedPtr, ug) == static_cast<int>(cp));

        // Walk ShapeDataInterface contours via slots 1, 6, 8, 9, 10!
        const auto* shape = static_cast<const av::sf::ArabicGlyphShape*>(
            reinterpret_cast<GetPermFn>(vtbl[14])(wrappedPtr, ug));
        CHECK(shape != nullptr && shape->vtable == av::sf::arabicGlyphShapeVtable());
        using IsEmptyFn   = bool(__fastcall*)(const void*);
        using StartPosFn  = unsigned(__fastcall*)(const void*);
        using StartPathFn = uint32_t(__fastcall*)(const void*, av::sf::SfShapePosInfo*, float*, uint32_t*);
        using ReadEdgeFn  = uint32_t(__fastcall*)(const void*, av::sf::SfShapePosInfo*, float*);
        using SkipPathFn  = void(__fastcall*)(const void*, av::sf::SfShapePosInfo*);

        CHECK(!reinterpret_cast<IsEmptyFn>(shape->vtable[1])(shape));
        av::sf::SfShapePosInfo pos{};
        pos.pos = reinterpret_cast<StartPosFn>(shape->vtable[6])(shape);
        CHECK(pos.pos == 0u);

        int contours = 0;
        int edges = 0;
        float startCoord[2]{};
        uint32_t styles[3]{};
        while (reinterpret_cast<StartPathFn>(shape->vtable[8])(shape, &pos, startCoord, styles) == av::sf::kShapeNewPath) {
            CHECK(styles[0] == 1u && styles[1] == 0u && styles[2] == 0u);
            CHECK(std::isfinite(startCoord[0]) && std::isfinite(startCoord[1]));
            ++contours;
            float ec[4]{};
            for (;;) {
                const uint32_t kind = reinterpret_cast<ReadEdgeFn>(shape->vtable[9])(shape, &pos, ec);
                if (kind == av::sf::kEdgeEndPath) break;
                CHECK(kind == av::sf::kEdgeLineTo || kind == av::sf::kEdgeQuadTo);
                CHECK(std::isfinite(ec[0]) && std::isfinite(ec[1]));
                if (kind == av::sf::kEdgeQuadTo) CHECK(std::isfinite(ec[2]) && std::isfinite(ec[3]));
                ++edges;
            }
        }
        CHECK(contours >= 1 && edges >= 3);

        // Verify SkipPathData drains cleanly to end of shape
        pos.pos = 0u;
        int skippedContours = 0;
        while (reinterpret_cast<StartPathFn>(shape->vtable[8])(shape, &pos, startCoord, styles) == av::sf::kShapeNewPath) {
            reinterpret_cast<SkipPathFn>(shape->vtable[10])(shape, &pos);
            ++skippedContours;
        }
        CHECK(skippedContours == contours);
    }

    // 4. Zero-width format chars (U+200C..U+200F) map to empty synthetic shape with 0 advance (zero tofu boxes!)
    for (uint16_t zw : {uint16_t{0x200Cu}, uint16_t{0x200Du}, uint16_t{0x200Eu}, uint16_t{0x200Fu}}) {
        const int gIdx = reinterpret_cast<GetGIdxFn>(vtbl[2])(wrappedPtr, zw);
        CHECK(gIdx >= static_cast<int>(av::sf::kArabicGlyphBase) && gIdx < 0xFFFF);
        const unsigned ug = static_cast<unsigned>(gIdx);
        CHECK(reinterpret_cast<GetAdvFn>(vtbl[3])(wrappedPtr, ug) == 0.0f);
        CHECK(reinterpret_cast<GetTexFn>(vtbl[10])(wrappedPtr, ug) == nullptr);
        CHECK(reinterpret_cast<GetCharFn>(vtbl[17])(wrappedPtr, ug) == static_cast<int>(zw));
        const auto* shape = static_cast<const av::sf::ArabicGlyphShape*>(
            reinterpret_cast<GetPermFn>(vtbl[14])(wrappedPtr, ug));
        CHECK(shape != nullptr);
        using IsEmptyFn = bool(__fastcall*)(const void*);
        CHECK(reinterpret_cast<IsEmptyFn>(shape->vtable[1])(shape));
    }

    // 5. Destroy wrapper via Scaleform Release -> MUST call UnregisterFontCache(+0x28) BEFORE Release(inner)!
    void* expectedUnregPtr = reinterpret_cast<uint8_t*>(wrappedPtr) + 0x28;
    sf_mock::mockRelease(wrappedPtr);
    CHECK(sf_mock::g_mock.unregisterCalls == 1);
    CHECK(sf_mock::g_mock.lastUnregisterPtr == expectedUnregPtr);
    CHECK(sf_mock::g_mock.unregBeforeInner);
    CHECK(sf_mock::g_mock.innerDestroyed);

    // 6. CJK safety guard: inner font with GetGlyphShapeCount() >= 0xE000 MUST be skipped cleanly!
    {
        auto* cjkInner = new sf_mock::MockInnerFont();
        cjkInner->base.vtable   = sf_mock::kMockInnerVtbl;
        cjkInner->base.refCount = 1L;
        cjkInner->base.ascent   = 820.0f;
        cjkInner->shapeCount    = av::sf::kArabicGlyphBase;
        sf_mock::MockFontResource cjkRes{};
        cjkRes.pFont = &cjkInner->base;
        const av::sf::WrapResult wCjk = av::sf::wrapFontResource(&cjkRes, rt, cache);
        CHECK(wCjk.status == av::sf::WrapStatus::SkippedTooManyGlyphs);
        CHECK(cjkRes.pFont == &cjkInner->base);
        sf_mock::mockRelease(&cjkInner->base);
    }

    // 7. Null / safety checks
    CHECK(av::sf::wrapFontResource(nullptr, rt, cache).status == av::sf::WrapStatus::SkippedNull);
    CHECK(!av::sf::resolveScaleformRuntime1021(nullptr, rt));
}

// ---- 10. Opt-In RAGE 9 g_TextMetaDataStore SwissTable Dumper Unit Tests -----------------------
namespace dump_mock {

struct MockTextEntry {
    const void* const* vtable = nullptr;
    const char*        utf8   = nullptr;
};

uint8_t __fastcall mockGetRecord(void* entry, uint32_t /*idx*/, av::dumper::RAGE9TextResult* out) {
    auto* e = static_cast<MockTextEntry*>(entry);
    if (!e || !e->utf8 || !out) return 0u;
    out->text = e->utf8;
    return 1u;
}

const void* const kMockTextEntryVtbl[2] = {
    nullptr,
    reinterpret_cast<const void*>(&mockGetRecord),
};

struct alignas(16) MockSwissGroup {
    uint8_t ctrl[16];
    struct Entry {
        uint32_t labelHash;
        uint32_t pad;
        void*    pEntry;
    } entries[16];
};
static_assert(sizeof(MockSwissGroup) == 0x110);

struct MockTextMap {
    uint32_t        numGroups = 0u;
    uint32_t        pad       = 0u;
    MockSwissGroup* groups    = nullptr;
};

struct MockDef {
    MockTextMap* pTextMap = nullptr;
};

struct MockPoolSlot {
    MockDef* pDef         = nullptr;  // +0x00
    uint32_t fileNameHash = 0u;       // +0x08
    uint32_t pad0C        = 0u;
    uint64_t pad10[2]{};              // stride = 0x20
};
static_assert(sizeof(MockPoolSlot) == 0x20);

}  // namespace dump_mock

void testTextMetaDataStoreDumper() {
    CHECK(av::dumper::escapeTsvField("A\tB\r\nC", 6) == "A\\tB\\r\\nC");

    // Build mock ITextEntry objects
    dump_mock::MockTextEntry e1{dump_mock::kMockTextEntryVtbl, "Account Picker"};
    dump_mock::MockTextEntry e2{dump_mock::kMockTextEntryVtbl, "Line1\r\nLine2\tTab"};
    dump_mock::MockTextEntry e3{dump_mock::kMockTextEntryVtbl, "Graphics Settings"};
    dump_mock::MockTextEntry e4{dump_mock::kMockTextEntryVtbl, "Override in Pack 2"};
    dump_mock::MockTextEntry eBad{dump_mock::kMockTextEntryVtbl, "Corrupted H2"};

    // Group 0 (File 0x11110001): 2 valid occupied, 1 empty (0x80), 1 deleted (0xFE), 1 H2 mismatch
    dump_mock::MockSwissGroup grp0{};
    std::memset(grp0.ctrl, 0x80, sizeof(grp0.ctrl));
    grp0.ctrl[0] = static_cast<uint8_t>(0x52F60F96u & 0x7Fu);
    grp0.entries[0] = {0x52F60F96u, 0u, &e1};
    grp0.ctrl[3] = 0xFEu;  // Deleted tombstone -> skip
    grp0.entries[3] = {0xDEAD0001u, 0u, &eBad};
    grp0.ctrl[5] = static_cast<uint8_t>(0x12345678u & 0x7Fu);
    grp0.entries[5] = {0x12345678u, 0u, &e2};
    grp0.ctrl[9] = 0x15u;  // Mismatches (0xAABBCC01 & 0x7F == 0x01) -> integrity skip!
    grp0.entries[9] = {0xAABBCC01u, 0u, &eBad};

    dump_mock::MockTextMap map0{1u, 0u, &grp0};
    dump_mock::MockDef def0{&map0};

    // Group 1 (File 0x22220002, streamed in on Pass 2): 1 brand-new label + 1 overlapping labelHash in new file
    dump_mock::MockSwissGroup grp1{};
    std::memset(grp1.ctrl, 0x80, sizeof(grp1.ctrl));
    grp1.ctrl[2] = static_cast<uint8_t>(0xCAFEBABEu & 0x7Fu);
    grp1.entries[2] = {0xCAFEBABEu, 0u, &e3};
    grp1.ctrl[7] = static_cast<uint8_t>(0x52F60F96u & 0x7Fu);
    grp1.entries[7] = {0x52F60F96u, 0u, &e4};

    dump_mock::MockTextMap map1{1u, 0u, &grp1};
    dump_mock::MockDef def1{&map1};

    dump_mock::MockPoolSlot pool[8]{};
    pool[0] = {&def0, 0x11110001u, 0u, {}};
    pool[1] = {&def1, 0x99999999u, 0u, {}};  // Unallocated bit -> MUST be ignored!
    pool[2] = {nullptr, 0x33330003u, 0u, {}}; // Null pDef even with bit set -> MUST be ignored!
    pool[3] = {&def1, 0x22220002u, 0u, {}};

    uint8_t allocBits[2] = {0x05u, 0x00u};  // Bits 0 & 2 set (slot 1 & 3 off on Pass 1)

    alignas(16) uint8_t storeMem[0x70]{};
    static const uint64_t kFakeVtable = 0x123456789ABCDEF0ull;
    static const uint64_t kWrongVtable = 0x0ull;
    *reinterpret_cast<const void**>(storeMem + 0x00) = &kFakeVtable;
    *reinterpret_cast<const void**>(storeMem + 0x38) = pool;
    *reinterpret_cast<uint32_t*>(storeMem + 0x40)    = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
    *reinterpret_cast<uint32_t*>(storeMem + 0x44)    = 8u;
    *reinterpret_cast<const void**>(storeMem + 0x60) = allocBits;

    const std::wstring outPath = avTestTempPath(L"av_test_dump_gxt2.tsv");
    DeleteFileW(outPath.c_str());

    // 1. Fail-closed vtable mismatch guard
    const av::dumper::DumpStats badSt = av::dumper::dumpTextMetaDataStore(storeMem, &kWrongVtable, outPath, nullptr, 1u);
    CHECK(!badSt.ok);
    CHECK(GetFileAttributesW(outPath.c_str()) == INVALID_FILE_ATTRIBUTES);

    // 2. Pass 1 snapshot (slots 0 & 2 allocated; slot 2 null pDef -> 1 loaded slot, 2 valid entries, 1 H2 mismatch)
    const av::dumper::DumpStats st1 = av::dumper::dumpTextMetaDataStore(storeMem, &kFakeVtable, outPath, nullptr, 1u);
    CHECK(st1.ok);
    CHECK(st1.poolCapacity == 8u && st1.slotStride == 0x20u);
    CHECK(st1.loadedSlots == 1u);
    CHECK(st1.totalEntries == 2u);
    CHECK(st1.uniqueLabels == 2u);
    CHECK(st1.mergedPairs == 2u);
    CHECK(st1.hashMismatchCount == 1u);

    // 3. Pass 2 multi-pass merge: unload slot 0, stream in slot 3 -> must preserve Pass 1 + merge Pass 2!
    allocBits[0] = 0x08u;  // Only bit 3 set now
    const av::dumper::DumpStats st2 = av::dumper::dumpTextMetaDataStore(storeMem, &kFakeVtable, outPath, nullptr, 2u);
    CHECK(st2.ok);
    CHECK(st2.loadedSlots == 1u);
    CHECK(st2.totalEntries == 2u);
    CHECK(st2.mergedPairs == 4u);   // 2 from Pass 1 + 2 from Pass 2!
    CHECK(st2.uniqueLabels == 3u);  // 0x52F60F96, 0x12345678, 0xCAFEBABE

    {
        std::ifstream in(outPath, std::ios::binary);
        CHECK(in.good());
        std::ostringstream ss;
        ss << in.rdbuf();
        const std::string tsv = ss.str();
        CHECK(tsv.find("0x11110001\t0x52F60F96\tAccount Picker\n") != std::string::npos);
        CHECK(tsv.find("0x11110001\t0x12345678\tLine1\\r\\nLine2\\tTab\n") != std::string::npos);
        CHECK(tsv.find("0x22220002\t0x52F60F96\tOverride in Pack 2\n") != std::string::npos);
        CHECK(tsv.find("0x22220002\t0xCAFEBABE\tGraphics Settings\n") != std::string::npos);
        CHECK(tsv.find("Corrupted H2") == std::string::npos);
        CHECK(tsv.find("0x99999999") == std::string::npos);
    }
    CHECK(DeleteFileW(outPath.c_str()) != FALSE);

    // Optional live Golden Mix pack verification (loads generated 4,000+ hash arabic_labels.tsv via real TextPack!)
    const std::wstring livePackPath = avTestSourcePath(L"data\\arabic_labels.tsv");
    if (GetFileAttributesW(livePackPath.c_str()) != INVALID_FILE_ATTRIBUTES) {
        av::TextPack livePack;
        const size_t nLive = livePack.loadLabelsTsvFile(livePackPath, av::shaper::ShapingMode::VisualRtl, false);
        livePack.finalize();
        CHECK(nLive >= 3500);
        CHECK(livePack.labelCount() == nLive);  // 0 duplicate hashes in generated TSV!
        CHECK(livePack.findLabelText(0x52F60F96u) != nullptr);
        const std::string lbl52f6(livePack.findLabelText(0x52F60F96u));
        CHECK(lbl52f6 == av::shaper::shapeVisualRtlUtf8("الإعدادات") ||
              lbl52f6 == av::shaper::shapeVisualRtlUtf8("اختيار الحساب"));
        CHECK(livePack.findLabelText(0x85D37A2Bu) != nullptr);
        CHECK(std::string(livePack.findLabelText(0x85D37A2Bu)) == av::shaper::shapeVisualRtlUtf8("السرد الصوتي (إيقاف)"));
        CHECK(livePack.findLabelText(0x1BED45EDu) != nullptr);
        CHECK(std::string(livePack.findLabelText(0x1BED45EDu)) == av::shaper::shapeVisualRtlUtf8("ميل/س"));
        // Single-letter button glyphs & F must NOT be translated in arabic_labels.tsv!
        CHECK(livePack.findLabelText(0xAB436933u) == nullptr);  // A
        CHECK(livePack.findLabelText(0xFDE70B12u) == nullptr);  // Y
        CHECK(livePack.findLabelText(0xD7D5DB3Du) == nullptr);  // F
    }
}

// ---- 11. Phase-3 RAGE 9 Tag Parser, Logical RTL Pre-Wrapper & Speaker Reorder Tests -----------
void testPhase3ShaperUpgrades() {
    // 1. All 5 real GTA VI 1.0.2.1 RAGE 9 tag patterns preserved untouched inside VisualRtl Arabic:
    const std::string t1 = av::shaper::shapeVisualRtlUtf8("تخطّي الرحلة (~1$~)");
    CHECK(t1.find("~1$~") != std::string::npos);

    const std::string t2 = av::shaper::shapeVisualRtlUtf8("~BLIP_OBJECTIVE|COLOR_MISSION_STORY~ المهام الرئيسية");
    CHECK(t2.find("~BLIP_OBJECTIVE|COLOR_MISSION_STORY~") != std::string::npos);

    const std::string t3 = av::shaper::shapeVisualRtlUtf8("اضغط ~INPUT_ATTACK|PromptId=CTX_SWING,Gutter~ للتأرجح");
    CHECK(t3.find("~INPUT_ATTACK|PromptId=CTX_SWING,Gutter~") != std::string::npos);

    const std::string longFishingTag =
        "~INPUT_VEH_MOVE_LEFT_ONLY|INPUT_VEH_MOVE_RIGHT_ONLY|PromptId=CTX_FISHING_MULTI_AXIS_REEL_CONTROL,Gutter,UrgentPulse~";
    CHECK(longFishingTag.size() >= 112 && longFishingTag.size() <= 162);
    const std::string t4 = av::shaper::shapeVisualRtlUtf8("استخدم " + longFishingTag + " للصيد");
    CHECK(t4.find(longFishingTag) != std::string::npos);

    const std::string t5 = av::shaper::shapeVisualRtlUtf8("الجو حار ~BLIP_EMOJI_SWEAT ~ اليوم");
    CHECK(t5.find("~BLIP_EMOJI_SWEAT ~") != std::string::npos);

    // Edge cases: prose tildes, non-prefix trailing space, double space, empty ~~, unclosed, >160 chars
    const std::string prose = av::shaper::shapeVisualRtlUtf8("حوالي ~50 متر و ~100 متر");
    CHECK(prose.find("~50 متر") == std::string::npos);
    CHECK(prose.find(av::shaper::shapeVisualRtlUtf8("متر")) != std::string::npos);

    const std::string nonPfxSpace = av::shaper::shapeVisualRtlUtf8("رقم ~50 ~ نص");
    CHECK(nonPfxSpace.find("~50 ~") == std::string::npos);  // Not a known RAGE prefix -> not opaque tag

    const std::string dblSpace = av::shaper::shapeVisualRtlUtf8("أيقونة ~BLIP_FOO  ~ هنا");
    CHECK(dblSpace.find("~BLIP_FOO  ~") == std::string::npos);

    const std::string emptyTag = av::shaper::shapeVisualRtlUtf8("نص ~~ هنا");
    CHECK(emptyTag.find(av::shaper::shapeVisualRtlUtf8("نص")) != std::string::npos);

    const std::string unclosed = av::shaper::shapeVisualRtlUtf8("اضغط ~INPUT_SPRINT");
    CHECK(unclosed.find(av::shaper::shapeVisualRtlUtf8("اضغط")) != std::string::npos);

    const std::string over160 = "~INPUT_" + std::string(160, 'A') + "~";
    const std::string tOver = av::shaper::shapeVisualRtlUtf8("قبل " + over160 + " بعد");
    CHECK(tOver.find(av::shaper::shapeVisualRtlUtf8("قبل")) != std::string::npos);

    // 2. Logical RTL Multi-Line Pre-Wrapper (wrapRtlLogical)
    const std::string shortLine = "مرحبا بك في ليونيدا";
    CHECK(av::shaper::wrapRtlLogical(shortLine, 0) == shortLine);
    CHECK(av::shaper::wrapRtlLogical(shortLine, 40) == shortLine);

    const std::string longAr = "السطر الأول من الرسالة يظهر في الأعلى والسطر الثاني يظهر في الأسفل";
    const std::string wrapped = av::shaper::wrapRtlLogical(longAr, 32);
    const size_t nl = wrapped.find("~n~");
    CHECK(nl != std::string::npos);
    const std::string visWrapped = av::shaper::shapeVisualRtlUtf8(wrapped);
    const size_t visNl = visWrapped.find("~n~");
    CHECK(visNl != std::string::npos);
    // Top-to-bottom invariant: "الأول" MUST sit on visual line 1 (before ~n~) and "الأسفل" on line 2 (after ~n~)!
    CHECK(visWrapped.find(av::shaper::shapeVisualRtlUtf8("الأول")) < visNl);
    CHECK(visWrapped.find(av::shaper::shapeVisualRtlUtf8("الأسفل")) > visNl);

    // Mixed English & currency preserved intact across wrap + VisualRtl (at 25 cols, "Vice City" lands together on line 2!)
    const std::string mixedWrap = av::shaper::wrapRtlLogical(
        "مرحبا Jason و Lucia في Vice City والمبلغ المطلوب هو $100 الآن", 25);
    const std::string mixedVis = av::shaper::shapeVisualRtlUtf8(mixedWrap);
    CHECK(mixedVis.find("~n~") != std::string::npos);
    CHECK(mixedVis.find("Jason") != std::string::npos);
    CHECK(mixedVis.find("Lucia") != std::string::npos);
    CHECK(mixedVis.find("Vice City") != std::string::npos);
    CHECK(mixedVis.find("$100") != std::string::npos);

    // Tags NEVER split (including ~BLIP_EMOJI_SWEAT ~ with internal space!), color tags count as 0 cols
    const std::string tagLine = "~r~اضغط ~INPUT_SPRINT~ للركض السريع ~BLIP_EMOJI_SWEAT ~ بعيدًا عن الخطر~s~";
    const std::string tagWrapped = av::shaper::wrapRtlLogical(tagLine, 24);
    CHECK(tagWrapped.find("~INPUT_SPRINT~") != std::string::npos);
    CHECK(tagWrapped.find("~BLIP_EMOJI_SWEAT ~") != std::string::npos);
    CHECK(tagWrapped.find("~r~") != std::string::npos);
    CHECK(tagWrapped.find("~s~") != std::string::npos);

    // Combining Arabic diacritics count as 0 cols (5-letter word with 5 harakat fits easily in 8 cols!)
    const std::string harakatWord = av::shaper::utf32ToUtf8(
        {0x0643u, 0x064Eu, 0x062Au, 0x064Eu, 0x0628u, 0x064Eu, ' ', 0x0628u, 0x064Eu, 0x062Au, 0x064Eu});
    CHECK(av::shaper::wrapRtlLogical(harakatWord, 8) == harakatWord);

    // Explicit breaks preserved & overlong single token causes ZERO infinite loop
    CHECK(av::shaper::wrapRtlLogical("أول~n~ثاني\nثالث<br>رابع", 20) == "أول~n~ثاني\nثالث<br>رابع");
    const std::string overlong = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 نهاية";
    const std::string overWrap = av::shaper::wrapRtlLogical(overlong, 10);
    CHECK(overWrap == "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789~n~نهاية");

    // 3. SubtitleFormatSpeaker already-Arabic speaker prefix reordering (ZERO double-shaping!)
    const std::string visSpk   = av::shaper::shapeVisualRtlUtf8("جيسون");
    const std::string visLine1 = av::shaper::shapeVisualRtlUtf8("انتظر لحظة!");
    const std::string visLine2 = av::shaper::shapeVisualRtlUtf8("الشرطة قادمة.");

    // Single-line Arabic speaker + Arabic body
    const std::string inSingleAr = "~HC_0xFFAA00~" + visSpk + ":~s~ " + visLine1;
    CHECK(av::shaper::reorderAlreadyArabicSpeakerLine(inSingleAr) ==
          (visLine1 + " ~HC_0xFFAA00~:" + visSpk + "~s~"));

    // Multi-line (~n~) Arabic speaker + 2-line Arabic body
    const std::string inMultiAr = "~HC_0xFFAA00~" + visSpk + ":~s~ " + visLine1 + "~n~" + visLine2;
    CHECK(av::shaper::reorderAlreadyArabicSpeakerLine(inMultiAr) ==
          (visLine1 + " ~HC_0xFFAA00~:" + visSpk + "~s~~n~" + visLine2));

    // Latin speaker + Arabic body
    const std::string inLatinSpk = "~HC_0x00CCFF~Jason:~s~ " + visLine1;
    CHECK(av::shaper::reorderAlreadyArabicSpeakerLine(inLatinSpk) ==
          (visLine1 + " ~HC_0x00CCFF~:Jason~s~"));

    // Pure English passthrough (must NOT reorder!)
    char buf[256]{};
    CHECK(!av::shaper::reorderAlreadyArabicSpeakerLine("~HC_0xFFAA00~Jason:~s~ Hold on!", buf, sizeof(buf)));
    CHECK(av::shaper::reorderAlreadyArabicSpeakerLine("~HC_0xFFAA00~Jason:~s~ Hold on!") ==
          "~HC_0xFFAA00~Jason:~s~ Hold on!");

    // Speaker containing ~n~ is rejected cleanly
    CHECK(!av::shaper::reorderAlreadyArabicSpeakerLine("~r~خط~n~آخر:~s~ " + visLine1, buf, sizeof(buf)));

    // Exact dstCap boundary: fail closed if output + NUL won't fit completely (never truncate mid-tag!)
    const std::string expectedSingle = visLine1 + " ~HC_0xFFAA00~:" + visSpk + "~s~";
    std::vector<char> exactBuf(expectedSingle.size() + 1u, '\x7F');
    CHECK(!av::shaper::reorderAlreadyArabicSpeakerLine(inSingleAr, exactBuf.data(), 5u));
    CHECK(!av::shaper::reorderAlreadyArabicSpeakerLine(inSingleAr, exactBuf.data(), expectedSingle.size()));
    CHECK(av::shaper::reorderAlreadyArabicSpeakerLine(inSingleAr, exactBuf.data(), expectedSingle.size() + 1u));
    CHECK(std::string(exactBuf.data()) == expectedSingle);
}

// ---- 12. AVPK + TSV Layering & avpack_builder.exe Offline Compiler Round-Trip -----------------
void testAvpackBuilderAndLayering() {
    // 1. TextPack::unfinalizeForOverride() layering test
    av::TextPack base;
    base.addLabel(0x11110001u, "قديم", av::shaper::ShapingMode::VisualRtl);
    base.addLabel(0x11110002u, "ثابت", av::shaper::ShapingMode::VisualRtl);
    base.addSubtitle("Keep sub", "ترجمة قديمة", av::shaper::ShapingMode::VisualRtl);
    base.finalize();

    const std::wstring baseBin = avTestTempPath(L"av_test_layer.bin");
    CHECK(base.saveBinary(baseBin));

    av::TextPack layered;
    CHECK(layered.loadBinary(baseBin));
    layered.unfinalizeForOverride();
    layered.loadLabelsTsvText("0x11110001\tجديد\n0x11110003\tمضاف\n", layered.shapingMode(), false);
    layered.finalize();
    CHECK(layered.labelCount() == 3);
    CHECK(layered.subtitleCount() == 1);
    CHECK(std::string(layered.findLabelText(0x11110001u)) == av::shaper::shapeVisualRtlUtf8("جديد"));
    CHECK(std::string(layered.findLabelText(0x11110002u)) == av::shaper::shapeVisualRtlUtf8("ثابت"));
    CHECK(std::string(layered.findLabelText(0x11110003u)) == av::shaper::shapeVisualRtlUtf8("مضاف"));
    CHECK(layered.findSubtitleExact("Keep sub") != nullptr);
    DeleteFileW(baseBin.c_str());

    // 2. Execute avpack_builder.exe end-to-end if built alongside av_tests.exe
    wchar_t exePath[MAX_PATH]{};
    const DWORD len = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    CHECK(len > 0 && len < MAX_PATH);
    std::wstring dir(exePath, len);
    const size_t slash = dir.find_last_of(L"\\/");
    dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);

    const std::wstring builderExe = dir + L"avpack_builder.exe";
    if (GetFileAttributesW(builderExe.c_str()) == INVALID_FILE_ATTRIBUTES) return;

    const std::wstring tmpLbl = dir + L"_avpack_test_lbl.tsv";
    const std::wstring tmpSub = dir + L"_avpack_test_sub.tsv";
    const std::wstring tmpOut = dir + L"_avpack_test_out.bin";
    DeleteFileW(tmpLbl.c_str());
    DeleteFileW(tmpSub.c_str());
    DeleteFileW(tmpOut.c_str());

    {
        std::ofstream lf(tmpLbl, std::ios::binary | std::ios::trunc);
        lf << "0x52F60F96\tاختيار الحساب\tui\t0\n";
        lf << "0x22220001\tهذا نص تعليمي طويل جدًا يجب أن يلتف تلقائيًا من الأعلى إلى الأسفل\thelp\t28\n";
        lf << "0x22220002\tرسالة جوال طويلة جدًا ستلتف عند اثنين وثلاثين عمودًا تلقائيًا\tphone\t0xB72C255C\n";
    }
    {
        std::ofstream sf(tmpSub, std::ios::binary | std::ios::trunc);
        sf << "Long subtitle line\tهذه ترجمة حوار طويلة جدًا تختبر التفاف السطور تلقائيًا في ملف الترجمة\n";
    }

    std::wstring cmd = L"\"" + builderExe + L"\" --labels \"" + tmpLbl + L"\" --subtitles \"" + tmpSub +
                       L"\" --wrap-by-table --out \"" + tmpOut + L"\"";
    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};
    std::vector<wchar_t> cmdBuf(cmd.begin(), cmd.end());
    cmdBuf.push_back(L'\0');
    const BOOL okSpawn = CreateProcessW(nullptr, cmdBuf.data(), nullptr, nullptr, FALSE,
                                        CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi);
    CHECK(okSpawn != FALSE);
    if (okSpawn) {
        WaitForSingleObject(pi.hProcess, 15000);
        DWORD exitCode = 999;
        GetExitCodeProcess(pi.hProcess, &exitCode);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        CHECK(exitCode == 0u);
    }

    av::TextPack built;
    CHECK(built.loadBinary(tmpOut));
    CHECK(built.labelCount() == 3);
    CHECK(built.subtitleCount() == 1);
    CHECK(std::string(built.findLabelText(0x52F60F96u)) == av::shaper::shapeVisualRtlUtf8("اختيار الحساب"));
    // Wrapped help label & phone label MUST contain ~n~
    CHECK(std::string(built.findLabelText(0x22220001u)).find("~n~") != std::string::npos);
    CHECK(std::string(built.findLabelText(0x22220002u)).find("~n~") != std::string::npos);
    // Wrapped subtitle (50 cols via --wrap-by-table) MUST contain ~n~
    const char* builtSub = built.findSubtitleExact("Long subtitle line");
    CHECK(builtSub != nullptr && std::string(builtSub).find("~n~") != std::string::npos);

    DeleteFileW(tmpLbl.c_str());
    DeleteFileW(tmpSub.c_str());
    DeleteFileW(tmpOut.c_str());
}

// ---- 13. FullGameTableDumper Mock Streaming State Machine Tests -------------------------------
namespace full_dump_mock {

struct alignas(16) MockTableNameGroup {
    uint8_t ctrl[16];
    struct Slot {
        uint32_t tableHash;
        uint32_t assetHash;
        uint32_t activeIdx;
    } slots[16];
};
static_assert(sizeof(MockTableNameGroup) == 0xD0);

struct MockStreamState {
    uint32_t baseIndex  = 500u;
    uint32_t poolCap    = 4u;
    uint32_t reqCount   = 0u;
    uint32_t relCount   = 0u;
    int      activeReqs = 0;
    bool     oobCalled  = false;
    uint32_t pollCounts[8]{};
    uint32_t reqAttempts[8]{};
    bool     slot3SucceedsOnRetry = false;
    dump_mock::MockTextMap* maps[8]{};  // slot 0: resident, 1&2: load after 2 polls, 3: times out (or recovers on retry!)
    bool loaded[8] = {true, false, false, false, false, false, false, false};
};

MockStreamState g_st{};

void __fastcall mResolve(uint32_t* outIdx, uint32_t assetHash) {
    if (assetHash >= 0xAA000000u && assetHash < 0xAA000008u) {
        *outIdx = g_st.baseIndex + (assetHash - 0xAA000000u);
    } else {
        *outIdx = av::dumper::FullGameTableDumper::kInvalidStrIndex;
    }
}

void __fastcall mRequest(uint32_t* req, uint32_t strIndex, uint32_t /*flags*/) {
    if ((strIndex & 0x0FFFFFFFu) >= g_st.baseIndex + g_st.poolCap) g_st.oobCalled = true;
    const uint32_t slot = (strIndex & 0x0FFFFFFFu) - g_st.baseIndex;
    if (slot < 8u) ++g_st.reqAttempts[slot];
    ++g_st.reqCount;
    ++g_st.activeReqs;
    *req = 0x10000000u | (strIndex & 0x0FFFFFFFu);
}

bool __fastcall mHasLoaded(uint32_t* req) {
    const uint32_t slot = (*req & 0x0FFFFFFFu) - g_st.baseIndex;
    if (slot >= g_st.poolCap || slot >= 8u) return false;
    if (slot == 3u && !(g_st.slot3SucceedsOnRetry && g_st.reqAttempts[3] >= 2u)) {
        return false;  // Simulate stuck/slow archive -> times out, releases, and retries!
    }
    ++g_st.pollCounts[slot];
    if (g_st.pollCounts[slot] >= 2u) {
        g_st.loaded[slot] = true;
        *req |= 0x40000000u;
        return true;
    }
    return false;
}

void __fastcall mRelease(uint32_t* req) {
    ++g_st.relCount;
    --g_st.activeReqs;
    *req = av::dumper::FullGameTableDumper::kInvalidStrIndex;
}

const void* __fastcall mGetSlotObject(uint32_t slotIdx) {
    if (slotIdx >= g_st.poolCap) {
        g_st.oobCalled = true;
        return nullptr;
    }
    if (slotIdx < 8u && g_st.loaded[slotIdx]) return g_st.maps[slotIdx];
    return nullptr;
}

}  // namespace full_dump_mock

void testFullGameTableDumper() {
    full_dump_mock::g_st = full_dump_mock::MockStreamState{};

    dump_mock::MockTextEntry e0{dump_mock::kMockTextEntryVtbl, "Resident Global"};
    dump_mock::MockTextEntry e1{dump_mock::kMockTextEntryVtbl, "Streamed Mission 1"};
    dump_mock::MockTextEntry e2{dump_mock::kMockTextEntryVtbl, "Streamed Mission 2\nLine2"};
    dump_mock::MockTextEntry e3{dump_mock::kMockTextEntryVtbl, "Shared Label Hash"};

    dump_mock::MockSwissGroup g0{}, g1{}, g2{};
    std::memset(g0.ctrl, 0x80, sizeof(g0.ctrl));
    std::memset(g1.ctrl, 0x80, sizeof(g1.ctrl));
    std::memset(g2.ctrl, 0x80, sizeof(g2.ctrl));
    g0.ctrl[0] = static_cast<uint8_t>(0x10000001u & 0x7Fu); g0.entries[0] = {0x10000001u, 0u, &e0};
    g1.ctrl[1] = static_cast<uint8_t>(0x10000002u & 0x7Fu); g1.entries[1] = {0x10000002u, 0u, &e1};
    g1.ctrl[2] = static_cast<uint8_t>(0x10000003u & 0x7Fu); g1.entries[2] = {0x10000003u, 0u, &e3};
    g2.ctrl[3] = static_cast<uint8_t>(0x10000003u & 0x7Fu); g2.entries[3] = {0x10000003u, 0u, &e2};

    dump_mock::MockTextMap m0{1u, 0u, &g0};
    dump_mock::MockTextMap m1{1u, 0u, &g1};
    dump_mock::MockTextMap m2{1u, 0u, &g2};
    full_dump_mock::g_st.maps[0] = &m0;
    full_dump_mock::g_st.maps[1] = &m1;
    full_dump_mock::g_st.maps[2] = &m2;

    full_dump_mock::MockTableNameGroup tgrp{};
    std::memset(tgrp.ctrl, 0x80, sizeof(tgrp.ctrl));
    // Valid H2 control bytes strictly match (tableHash & 0x7Fu) per 0x03758DB1!
    tgrp.ctrl[0] = static_cast<uint8_t>(0xBB000000u & 0x7Fu); tgrp.slots[0] = {0xBB000000u, 0xAA000000u, 0u};  // Already loaded
    tgrp.ctrl[2] = static_cast<uint8_t>(0xBB000001u & 0x7Fu); tgrp.slots[2] = {0xBB000001u, 0xAA000001u, 0u};  // Loads after 2 polls
    tgrp.ctrl[4] = static_cast<uint8_t>(0xBB000002u & 0x7Fu); tgrp.slots[4] = {0xBB000002u, 0xAA000002u, 0u};  // Loads after 2 polls
    tgrp.ctrl[6] = static_cast<uint8_t>(0xBB000003u & 0x7Fu); tgrp.slots[6] = {0xBB000003u, 0xAA000003u, 0u};  // Times out -> Release!
    tgrp.ctrl[7] = 0x55u;                                     tgrp.slots[7] = {0xBB000007u, 0xAA000007u, 0u};  // H2 mismatch (0x07 != 0x55) -> skip!
    tgrp.ctrl[8] = static_cast<uint8_t>(0xBB000004u & 0x7Fu); tgrp.slots[8] = {0xBB000004u, 0xAA000004u, 0u};  // slotIdx 4 >= poolCap 4 -> OOB skip!
    tgrp.ctrl[9] = 0xFEu;                                     tgrp.slots[9] = {0xDEAD0000u, 0xDEAD0001u, 0u};  // Deleted -> skip!

    uint32_t numMapGroups = 1u;
    const uint8_t* mapGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrp);

    av::dumper::StreamingRuntimeFns srt{};
    srt.storeBaseIndexPtr    = &full_dump_mock::g_st.baseIndex;
    srt.storePoolCapPtr      = &full_dump_mock::g_st.poolCap;
    srt.tableMapNumGroupsPtr = &numMapGroups;
    srt.tableMapGroupsPtr    = &mapGroupsPtr;
    srt.resolveStrIndex      = &full_dump_mock::mResolve;
    srt.request              = &full_dump_mock::mRequest;
    srt.hasLoaded            = &full_dump_mock::mHasLoaded;
    srt.release              = &full_dump_mock::mRelease;
    srt.getSlotObject        = &full_dump_mock::mGetSlotObject;

    const std::wstring outPath = avTestTempPath(L"av_test_full_dump.tsv");
    DeleteFileW(outPath.c_str());

    av::dumper::FullGameTableDumper dumper;
    CHECK(dumper.init(srt, outPath, nullptr, 0ull, 0ull));

    uint64_t fakeClock = GetTickCount64();
    for (int step = 0; step < 600 && !dumper.isFinished(); ++step) {
        dumper.tick(fakeClock);
        fakeClock += 25ull;
    }

    CHECK(dumper.isFinished());
    CHECK(dumper.stats().ok);
    CHECK(dumper.stats().tablesFound == 5u);   // 4 in-bounds + 1 OOB; H2 mismatch & deleted were skipped!
    CHECK(dumper.stats().tablesDumped == 3u);
    CHECK(dumper.stats().tablesRetried == 2u); // Slot 3 retried kDefaultMaxRetries (2) times before exhausting!
    CHECK(dumper.stats().tablesSkipped == 2u); // 1 exhausted timeout + 1 slotIdx >= poolCap!
    CHECK(dumper.stats().totalRows == 4u);
    CHECK(dumper.stats().uniqueHashes == 3u);
    // Out-of-bounds slotIdx (4 >= poolCap 4) MUST NEVER reach getSlotObject or request!
    CHECK(!full_dump_mock::g_st.oobCalled);
    // Resident table 0 was NEVER requested/released; tables 1&2 requested once, slot 3 requested 1+2=3 times, ALL 5 released!
    CHECK(full_dump_mock::g_st.reqCount == 5u);
    CHECK(full_dump_mock::g_st.relCount == 5u);
    CHECK(full_dump_mock::g_st.activeReqs == 0);

    {
        std::ifstream in(outPath, std::ios::binary);
        CHECK(in.good());
        std::ostringstream ss;
        ss << in.rdbuf();
        const std::string tsv = ss.str();
        CHECK(tsv.find("0xBB000000\t0xAA000000\t0x10000001\tResident Global\n") != std::string::npos);
        CHECK(tsv.find("0xBB000001\t0xAA000001\t0x10000002\tStreamed Mission 1\n") != std::string::npos);
        CHECK(tsv.find("0xBB000002\t0xAA000002\t0x10000003\tStreamed Mission 2\\nLine2\n") != std::string::npos);
    }
    CHECK(DeleteFileW(outPath.c_str()) != FALSE);

    // Sub-test: verify kMaxResidentPerTick (4) batches 5 already-resident tables across 2 ticks cleanly!
    full_dump_mock::g_st = full_dump_mock::MockStreamState{};
    full_dump_mock::g_st.poolCap = 6u;
    full_dump_mock::MockTableNameGroup tgrpRes{};
    std::memset(tgrpRes.ctrl, 0x80, sizeof(tgrpRes.ctrl));
    for (uint32_t r = 0u; r < 5u; ++r) {
        full_dump_mock::g_st.maps[r] = &m0;
        full_dump_mock::g_st.loaded[r] = true;
        const uint32_t th = 0xCC000000u + r;
        tgrpRes.ctrl[r] = static_cast<uint8_t>(th & 0x7Fu);
        tgrpRes.slots[r] = {th, 0xAA000000u + r, 0u};
    }
    const uint8_t* resGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrpRes);
    srt.tableMapGroupsPtr = &resGroupsPtr;

    av::dumper::FullGameTableDumper resDumper;
    CHECK(resDumper.init(srt, outPath, nullptr, 0ull, 0ull));
    resDumper.tick(fakeClock);
    // Tick 1 must stop at 4 resident tables (no single-frame hitch on large resident sets!).
    CHECK(!resDumper.isFinished());
    CHECK(resDumper.stats().tablesDumped == 4u);
    fakeClock += 25ull;
    resDumper.tick(fakeClock);
    CHECK(resDumper.isFinished());
    CHECK(resDumper.stats().ok);
    CHECK(resDumper.stats().tablesDumped == 5u);
    CHECK(full_dump_mock::g_st.reqCount == 0u);
    CHECK(full_dump_mock::g_st.relCount == 0u);
    CHECK(DeleteFileW(outPath.c_str()) != FALSE);

    // Sub-test: verify isBootDelayElapsed & tryClaimThread NEVER latch early boot/Scaleform threads!
    av::dumper::FullGameTableDumper delayDumper;
    CHECK(!delayDumper.isBootDelayElapsed(GetTickCount64()));
    CHECK(delayDumper.init(srt, outPath, nullptr, 10000ull, 0ull));
    const uint64_t tInit = delayDumper.initMs();
    CHECK(tInit > 0ull);
    std::atomic<uint32_t> ownerTid{0u};
    // Underflow and pre-delay calls on early thread TID=111 MUST NOT latch ownerTid!
    CHECK(!delayDumper.isBootDelayElapsed(0ull));
    CHECK(!delayDumper.isBootDelayElapsed(tInit + 6000ull));
    CHECK(!delayDumper.isBootDelayElapsed(tInit + 9999ull));
    CHECK(!delayDumper.tryClaimThread(tInit + 6000ull, 111u, ownerTid));
    CHECK(ownerTid.load(std::memory_order_acquire) == 0u);
    CHECK(!delayDumper.tryClaimThread(tInit + 9999ull, 111u, ownerTid));
    CHECK(ownerTid.load(std::memory_order_acquire) == 0u);
    // Once boot delay elapses, gameplay thread TID=222 claims ownership cleanly and rejects TID=111!
    CHECK(delayDumper.isBootDelayElapsed(tInit + 10000ull));
    CHECK(delayDumper.tryClaimThread(tInit + 10000ull, 222u, ownerTid));
    CHECK(ownerTid.load(std::memory_order_acquire) == 222u);
    CHECK(!delayDumper.tryClaimThread(tInit + 10025ull, 111u, ownerTid));
    CHECK(delayDumper.tryClaimThread(tInit + 10025ull, 222u, ownerTid));
    delayDumper.abortAndReleaseAll();
    CHECK(!delayDumper.tryClaimThread(tInit + 10050ull, 222u, ownerTid));

    // Sub-test (v0.5.0): verify timed-out wave retry recovery + dual g_TableNameMap & g_TextMetaDataStore enumeration!
    full_dump_mock::g_st = full_dump_mock::MockStreamState{};
    full_dump_mock::g_st.poolCap = 6u;
    full_dump_mock::g_st.slot3SucceedsOnRetry = true;
    dump_mock::MockTextEntry eRetry{dump_mock::kMockTextEntryVtbl, "Recovered On Retry"};
    dump_mock::MockTextEntry eMetaOnly{dump_mock::kMockTextEntryVtbl, "MetaStore Only Table"};
    dump_mock::MockSwissGroup gRetry{}, gMeta{};
    std::memset(gRetry.ctrl, 0x80, sizeof(gRetry.ctrl));
    std::memset(gMeta.ctrl, 0x80, sizeof(gMeta.ctrl));
    gRetry.ctrl[0] = static_cast<uint8_t>(0x20000001u & 0x7Fu); gRetry.entries[0] = {0x20000001u, 0u, &eRetry};
    gMeta.ctrl[1]  = static_cast<uint8_t>(0x20000002u & 0x7Fu); gMeta.entries[1]  = {0x20000002u, 0u, &eMetaOnly};
    dump_mock::MockTextMap mRetry{1u, 0u, &gRetry};
    dump_mock::MockTextMap mMeta{1u, 0u, &gMeta};
    full_dump_mock::g_st.maps[0] = &m0;
    full_dump_mock::g_st.maps[3] = &mRetry;

    // Mock g_TextMetaDataStore containing slot 0 (already in g_TableNameMap -> MUST NOT duplicate)
    // and slot 5 (ONLY in g_TextMetaDataStore -> MUST be discovered & dumped!).
    dump_mock::MockDef def0{&m0};
    dump_mock::MockDef def5{&mMeta};
    dump_mock::MockPoolSlot metaPool[6]{};
    metaPool[0] = {&def0, 0xBB000000u, 0u, {}};
    metaPool[5] = {&def5, 0xDD000005u, 0u, {}};
    uint8_t metaAllocBits[2] = {static_cast<uint8_t>((1u << 0) | (1u << 5)), 0u};
    alignas(16) uint8_t metaStoreMem[0x70]{};
    static const uint64_t kMockMetaVt = 0xCAFE1021CAFE1021ull;
    *reinterpret_cast<const void**>(metaStoreMem + 0x00)     = &kMockMetaVt;
    *reinterpret_cast<const void**>(metaStoreMem + 0x38)     = metaPool;
    *reinterpret_cast<uint32_t*>(metaStoreMem + 0x40)        = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
    *reinterpret_cast<uint32_t*>(metaStoreMem + 0x44)        = 6u;
    *reinterpret_cast<const uint8_t**>(metaStoreMem + 0x60)  = metaAllocBits;

    full_dump_mock::MockTableNameGroup tgrpRetry{};
    std::memset(tgrpRetry.ctrl, 0x80, sizeof(tgrpRetry.ctrl));
    tgrpRetry.ctrl[0] = static_cast<uint8_t>(0xBB000000u & 0x7Fu); tgrpRetry.slots[0] = {0xBB000000u, 0xAA000000u, 0u};  // resident slot 0
    tgrpRetry.ctrl[1] = static_cast<uint8_t>(0xBB000003u & 0x7Fu); tgrpRetry.slots[1] = {0xBB000003u, 0xAA000003u, 0u};  // times out on try 1, succeeds on retry 1!
    const uint8_t* retryGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrpRetry);

    av::dumper::StreamingRuntimeFns srtDual = srt;
    srtDual.tableMapGroupsPtr       = &retryGroupsPtr;
    srtDual.textMetaDataStorePtr    = metaStoreMem;
    srtDual.textMetaDataStoreVtable = &kMockMetaVt;

    av::dumper::FullGameTableDumper dualDumper;
    CHECK(dualDumper.init(srtDual, outPath, nullptr, 0ull, 0ull, 2u));
    for (int step = 0; step < 400 && !dualDumper.isFinished(); ++step) {
        dualDumper.tick(fakeClock);
        fakeClock += 25ull;
    }
    CHECK(dualDumper.isFinished());
    CHECK(dualDumper.stats().ok);
    CHECK(dualDumper.stats().tablesRetried == 1u);
    CHECK(dualDumper.stats().metaStoreTablesAdded == 1u);  // Slot 5 added; slot 0 deduplicated!
    CHECK(dualDumper.stats().tablesDumped == 3u);          // Slot 0 + Slot 3 (recovered!) + Slot 5 (metaStore!)
    CHECK(dualDumper.stats().tablesSkipped == 0u);
    CHECK(full_dump_mock::g_st.activeReqs == 0);
    {
        std::ifstream in(outPath, std::ios::binary);
        std::ostringstream ss;
        ss << in.rdbuf();
        const std::string tsv = ss.str();
        CHECK(tsv.find("0xBB000003\t0xAA000003\t0x20000001\tRecovered On Retry\n") != std::string::npos);
        CHECK(tsv.find("0xDD000005\t0xDD000005\t0x20000002\tMetaStore Only Table\n") != std::string::npos);
        // Slot 0 must appear exactly once (no duplicate from g_TextMetaDataStore sweep!)
        const size_t first0 = tsv.find("0x10000001\tResident Global");
        CHECK(first0 != std::string::npos);
        CHECK(tsv.find("0x10000001\tResident Global", first0 + 1) == std::string::npos);
    }
    CHECK(DeleteFileW(outPath.c_str()) != FALSE);

    // Regression (Pass-1 P2): empty early-boot tick (empty g_TableNameMap + unpopulated/unready g_TextMetaDataStore)
    // MUST NOT prematurely latch metaStoreScanned_ — subsequent populated tick MUST enumerate BOTH sources cleanly!
    full_dump_mock::g_st = full_dump_mock::MockStreamState{};
    full_dump_mock::g_st.poolCap = 6u;
    full_dump_mock::g_st.maps[0] = &m0;

    full_dump_mock::MockTableNameGroup tgrpEarly{};
    std::memset(tgrpEarly.ctrl, 0x80, sizeof(tgrpEarly.ctrl));
    const uint8_t* earlyGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrpEarly);

    uint8_t earlyAllocBits[2] = {0u, 0u};
    alignas(16) uint8_t earlyStoreMem[0x70]{};
    // Tick 1: uninitialized header (null vtable -> readStoreHeaderSEH fails) + empty g_TableNameMap
    av::dumper::StreamingRuntimeFns srtEarly = srt;
    srtEarly.tableMapGroupsPtr       = &earlyGroupsPtr;
    srtEarly.textMetaDataStorePtr    = earlyStoreMem;
    srtEarly.textMetaDataStoreVtable = &kMockMetaVt;

    av::dumper::FullGameTableDumper earlyDumper;
    CHECK(earlyDumper.init(srtEarly, outPath, nullptr, 0ull, 0ull, 2u));
    earlyDumper.tick(fakeClock);
    CHECK(earlyDumper.state() == av::dumper::FullGameTableDumper::State::WaitingBoot);
    CHECK(!earlyDumper.isFinished());

    // Tick 2: valid header but 0 allocated slots + still-empty g_TableNameMap -> MUST STILL stay WaitingBoot & unlatched!
    *reinterpret_cast<const void**>(earlyStoreMem + 0x00)    = &kMockMetaVt;
    *reinterpret_cast<const void**>(earlyStoreMem + 0x38)    = metaPool;
    *reinterpret_cast<uint32_t*>(earlyStoreMem + 0x40)       = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
    *reinterpret_cast<uint32_t*>(earlyStoreMem + 0x44)       = 6u;
    *reinterpret_cast<const uint8_t**>(earlyStoreMem + 0x60) = earlyAllocBits;
    fakeClock += 25ull;
    earlyDumper.tick(fakeClock);
    CHECK(earlyDumper.state() == av::dumper::FullGameTableDumper::State::WaitingBoot);
    CHECK(!earlyDumper.isFinished());

    // Tick 3+: populate BOTH g_TableNameMap (slot 0) AND g_TextMetaDataStore (slot 0 + slot 5) -> MUST scan BOTH!
    tgrpEarly.ctrl[0] = static_cast<uint8_t>(0xBB000000u & 0x7Fu);
    tgrpEarly.slots[0] = {0xBB000000u, 0xAA000000u, 0u};
    earlyAllocBits[0] = static_cast<uint8_t>((1u << 0) | (1u << 5));
    for (int step = 0; step < 32 && !earlyDumper.isFinished(); ++step) {
        fakeClock += 25ull;
        earlyDumper.tick(fakeClock);
    }
    CHECK(earlyDumper.isFinished());
    CHECK(earlyDumper.stats().ok);
    CHECK(earlyDumper.stats().metaStoreTablesAdded == 1u);
    CHECK(earlyDumper.stats().tablesDumped == 2u);
    CHECK(earlyDumper.stats().tablesSkipped == 0u);
    {
        std::ifstream in(outPath, std::ios::binary);
        std::ostringstream ss;
        ss << in.rdbuf();
        const std::string tsv = ss.str();
        CHECK(tsv.find("0xBB000000\t0xAA000000\t0x10000001\tResident Global\n") != std::string::npos);
        CHECK(tsv.find("0xDD000005\t0xDD000005\t0x20000002\tMetaStore Only Table\n") != std::string::npos);
    }
    CHECK(DeleteFileW(outPath.c_str()) != FALSE);
}

// ---- 14. Pure C++20 Crypto (FIPS 180-4 / RFC 4231 / RFC 8439) & AVPK v2 Tamper Tests ----------
std::string bytesToHexLower(const uint8_t* data, size_t len) {
    static constexpr char kHex[] = "0123456789abcdef";
    std::string out;
    out.reserve(len * 2u);
    for (size_t i = 0u; i < len; ++i) {
        out.push_back(kHex[(data[i] >> 4) & 0xFu]);
        out.push_back(kHex[data[i] & 0xFu]);
    }
    return out;
}

std::vector<uint8_t> readWholeFileBytes(const std::wstring& path) {
    std::ifstream in(path, std::ios::binary);
    if (!in) return {};
    return std::vector<uint8_t>((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
}

bool writeWholeFileBytes(const std::wstring& path, const std::vector<uint8_t>& bytes) {
    std::ofstream out(path, std::ios::binary | std::ios::trunc);
    if (!out) return false;
    if (!bytes.empty()) {
        out.write(reinterpret_cast<const char*>(bytes.data()), static_cast<std::streamsize>(bytes.size()));
    }
    return out.good();
}

void testPackCryptoAndAvpkV2() {
    // 1. FIPS 180-4 SHA-256 Known-Answer Test Vectors
    uint8_t dig[32]{};
    av::crypto::sha256("", 0u, dig);
    CHECK(bytesToHexLower(dig, 32u) == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");

    av::crypto::sha256("abc", 3u, dig);
    CHECK(bytesToHexLower(dig, 32u) == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

    const char* sha56 = "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    av::crypto::sha256(sha56, std::strlen(sha56), dig);
    CHECK(bytesToHexLower(dig, 32u) == "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");

    // Multi-chunk streaming SHA-256 must match one-shot identically
    uint8_t digStream[32]{};
    {
        av::crypto::Sha256 s;
        s.update(sha56, 7u);
        s.update(sha56 + 7u, 19u);
        s.update(sha56 + 26u, std::strlen(sha56) - 26u);
        s.final(digStream);
    }
    CHECK(av::crypto::constantTimeEqual(dig, digStream, 32u));

    // 2. RFC 4231 HMAC-SHA256 Test Cases 1, 2 & 6 (key > 64B block size!)
    uint8_t mac[32]{};
    {
        uint8_t k1[20];
        std::memset(k1, 0x0B, sizeof(k1));
        av::crypto::hmacSha256(k1, sizeof(k1), "Hi There", 8u, mac);
        CHECK(bytesToHexLower(mac, 32u) == "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    }
    {
        const uint8_t k2[] = {'J', 'e', 'f', 'e'};
        const char* d2 = "what do ya want for nothing?";
        av::crypto::hmacSha256(k2, sizeof(k2), d2, std::strlen(d2), mac);
        CHECK(bytesToHexLower(mac, 32u) == "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }
    {
        uint8_t k6[131];
        std::memset(k6, 0xAA, sizeof(k6));
        const char* d6 = "Test Using Larger Than Block-Size Key - Hash Key First";
        av::crypto::hmacSha256(k6, sizeof(k6), d6, std::strlen(d6), mac);
        CHECK(bytesToHexLower(mac, 32u) == "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    // 3. RFC 8439 ChaCha20 Section 2.4.2 Encryption Test Vector (counter=1, 114-byte sunscreen plaintext)
    {
        uint8_t key[32]{};
        for (uint8_t i = 0u; i < 32u; ++i) key[i] = i;
        const uint8_t nonce[12] = {0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x4A, 0x00, 0x00, 0x00, 0x00};
        const char* pt =
            "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        const size_t ptLen = std::strlen(pt);
        CHECK(ptLen == 114u);

        std::vector<uint8_t> buf(reinterpret_cast<const uint8_t*>(pt), reinterpret_cast<const uint8_t*>(pt) + ptLen);
        av::crypto::chacha20Xor(key, 1u, nonce, buf.data(), buf.size());
        const std::string expectedHex =
            "6e2e359a2568f98041ba0728dd0d6981"
            "e97e7aec1d4360c20a27afccfd9fae0b"
            "f91b65c5524733ab8f593dabcd62b357"
            "1639d624e65152ab8f530c359f0861d8"
            "07ca0dbf500d6a6156a38e088a22b65e"
            "52bc514d16ccf806818ce91ab7793736"
            "5af90bbf74a35be6b40b8eedf2785e42"
            "874d";
        CHECK(bytesToHexLower(buf.data(), buf.size()) == expectedHex);

        // Decryption round-trip restores exact plaintext
        av::crypto::chacha20Xor(key, 1u, nonce, buf.data(), buf.size());
        CHECK(std::memcmp(buf.data(), pt, ptLen) == 0);
    }

    // 4. Constant-time comparison, domain-separated KDF, and unique nonce generation
    {
        const uint8_t a[4] = {1, 2, 3, 4};
        const uint8_t b[4] = {1, 2, 3, 5};
        CHECK(av::crypto::constantTimeEqual(a, a, 4u));
        CHECK(!av::crypto::constantTimeEqual(a, b, 4u));

        av::crypto::Avpk2Keys kDefault, kAlt;
        av::crypto::deriveAvpk2Keys("By LivingPrism", kDefault);
        av::crypto::deriveAvpk2Keys("By LivingPrism v4", kAlt);
        CHECK(!av::crypto::constantTimeEqual(kDefault.encKey, kDefault.macKey, 32u));
        CHECK(!av::crypto::constantTimeEqual(kDefault.encKey, kAlt.encKey, 32u));
        CHECK(!av::crypto::constantTimeEqual(kDefault.macKey, kAlt.macKey, 32u));

        uint8_t n1[12]{}, n2[12]{};
        av::crypto::generateFreshNonce12("payload", 7u, n1);
        av::crypto::generateFreshNonce12("payload", 7u, n2);
        CHECK(!av::crypto::constantTimeEqual(n1, n2, 12u));
    }

    // 5. AVPK v2 Authenticated Encrypted Round-Trip + Zero Plaintext on Disk + Brand Validation
    const std::wstring v2Path = avTestTempPath(L"av_test_v2_enc.bin");
    const std::wstring v1Path = avTestTempPath(L"av_test_v1_compat.bin");
    DeleteFileW(v2Path.c_str());
    DeleteFileW(v1Path.c_str());

    av::TextPack src;
    src.setShapingMode(av::shaper::ShapingMode::VisualRtl);
    src.addLabel(0x52F60F96u, "اختيار الحساب", av::shaper::ShapingMode::VisualRtl);
    src.addLabel(0x20260001u, "المزيج الذهبي لمدينة فايس سيتي", av::shaper::ShapingMode::VisualRtl);
    src.addSubtitle("Follow Jason.", "الحق جيسون يا واد!", av::shaper::ShapingMode::VisualRtl);
    src.finalize();

    // Reject unauthorized/malformed brand tags on save
    CHECK(!src.saveBinaryEncrypted(v2Path, "By SomeoneElse"));
    CHECK(!src.saveBinaryEncrypted(v2Path, ""));
    CHECK(!src.saveBinaryEncrypted(v2Path, "By LivingPrism 12345678901234567890"));  // > 31 bytes

    CHECK(src.saveBinaryEncrypted(v2Path, "By LivingPrism"));
    CHECK(src.saveBinary(v1Path));

    // Legacy AVPK v1 backward compatibility still loads cleanly!
    {
        av::TextPack v1Loaded;
        CHECK(v1Loaded.loadBinary(v1Path));
        CHECK(v1Loaded.loadedVersion() == 1u);
        CHECK(v1Loaded.loadedBrand().empty());
        CHECK(v1Loaded.labelCount() == 2u && v1Loaded.subtitleCount() == 1u);
        CHECK(std::string(v1Loaded.findLabelText(0x52F60F96u)) == av::shaper::shapeVisualRtlUtf8("اختيار الحساب"));
    }

    // Encrypted AVPK v2 round-trip verification
    av::TextPack v2Loaded;
    CHECK(v2Loaded.loadBinary(v2Path));
    CHECK(v2Loaded.loadedVersion() == 2u);
    CHECK(v2Loaded.loadedBrand() == "By LivingPrism");
    CHECK(v2Loaded.shapingMode() == av::shaper::ShapingMode::VisualRtl);
    CHECK(v2Loaded.labelCount() == 2u);
    CHECK(v2Loaded.subtitleCount() == 1u);
    const std::string shapedLbl1 = av::shaper::shapeVisualRtlUtf8("اختيار الحساب");
    const std::string shapedLbl2 = av::shaper::shapeVisualRtlUtf8("المزيج الذهبي لمدينة فايس سيتي");
    const std::string shapedSub1 = av::shaper::shapeVisualRtlUtf8("الحق جيسون يا واد!");
    CHECK(std::string(v2Loaded.findLabelText(0x52F60F96u)) == shapedLbl1);
    CHECK(std::string(v2Loaded.findLabelText(0x20260001u)) == shapedLbl2);
    CHECK(std::string(v2Loaded.findSubtitleExact("Follow Jason.")) == shapedSub1);

    // Zero plaintext strings on disk in encrypted AVPK v2 file!
    const std::vector<uint8_t> rawV2 = readWholeFileBytes(v2Path);
    CHECK(rawV2.size() > 0x70u);
    const std::string rawStr(reinterpret_cast<const char*>(rawV2.data()), rawV2.size());
    CHECK(rawStr.find("By LivingPrism") == 0x30u);  // Authenticated brand header present at +0x30
    CHECK(rawStr.find(shapedLbl1) == std::string::npos);
    CHECK(rawStr.find(shapedLbl2) == std::string::npos);
    CHECK(rawStr.find(shapedSub1) == std::string::npos);
    CHECK(rawStr.find("اختيار الحساب") == std::string::npos);

    // 6. Fail-Closed Tamper Suite (every single 1-bit tamper MUST fail closed!)
    const std::wstring tamperPath = avTestTempPath(L"av_test_v2_tamper.bin");
    auto expectTamperFail = [&](std::vector<uint8_t> mutated) {
        CHECK(writeWholeFileBytes(tamperPath, mutated));
        av::TextPack probe;
        CHECK(!probe.loadBinary(tamperPath));
        CHECK(!probe.isFinalized());
    };

    // 6a. Flip 1 bit in ciphertext payload
    {
        auto m = rawV2;
        m[0x70u + (m.size() - 0x70u) / 2u] ^= 0x01u;
        expectTamperFail(std::move(m));
    }
    // 6b. Flip 1 bit in brand ("By LivingPrism" -> "By XivingPrism")
    {
        auto m = rawV2;
        m[0x30u + 3u] = static_cast<uint8_t>('X');
        expectTamperFail(std::move(m));
    }
    // 6c. Mutate brand while keeping valid prefix ("By LivingPrism" -> "By LivingPrism!", brandLen 14 -> 15)
    {
        auto m = rawV2;
        m[0x2Cu] = 15u;
        m[0x30u + 14u] = static_cast<uint8_t>('!');
        expectTamperFail(std::move(m));
    }
    // 6d. Flip 1 bit in HMAC tag (+0x50..+0x6F)
    {
        auto m = rawV2;
        m[0x50u + 15u] ^= 0x80u;
        expectTamperFail(std::move(m));
    }
    // 6e. Flip 1 bit in nonce (+0x20..+0x2B)
    {
        auto m = rawV2;
        m[0x20u + 4u] ^= 0x04u;
        expectTamperFail(std::move(m));
    }
    // 6f. Flip 1 bit in reserved/mode (+0x0C)
    {
        auto m = rawV2;
        m[0x0Cu] ^= 0x01u;
        expectTamperFail(std::move(m));
    }
    // 6g. Truncate 1 byte off payload
    {
        auto m = rawV2;
        m.pop_back();
        expectTamperFail(std::move(m));
    }
    // 6h. Append 1 extra byte to file
    {
        auto m = rawV2;
        m.push_back(0x00u);
        expectTamperFail(std::move(m));
    }
    // 6i. Failed loadBinary MUST leave an already-loaded TextPack intact!
    CHECK(!v2Loaded.loadBinary(tamperPath));
    CHECK(v2Loaded.isFinalized() && v2Loaded.loadedVersion() == 2u && v2Loaded.labelCount() == 2u);

    // 7. End-to-end avpack_builder.exe --encrypt CLI verification
    wchar_t exePath[MAX_PATH]{};
    const DWORD len = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    if (len > 0 && len < MAX_PATH) {
        std::wstring dir(exePath, len);
        const size_t slash = dir.find_last_of(L"\\/");
        dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);
        const std::wstring builderExe = dir + L"avpack_builder.exe";
        if (GetFileAttributesW(builderExe.c_str()) != INVALID_FILE_ATTRIBUTES) {
            const std::wstring tmpLbl = dir + L"_avpack_v2_lbl.tsv";
            const std::wstring tmpOut = dir + L"_avpack_v2_out.bin";
            DeleteFileW(tmpLbl.c_str());
            DeleteFileW(tmpOut.c_str());
            {
                std::ofstream lf(tmpLbl, std::ios::binary | std::ios::trunc);
                lf << "0x52F60F96\tاختيار الحساب\t0xDB982272\n";
            }
            std::wstring cmd = L"\"" + builderExe + L"\" --labels \"" + tmpLbl +
                               L"\" --wrap-by-table --encrypt --brand \"By LivingPrism\" --out \"" + tmpOut + L"\"";
            STARTUPINFOW si{};
            si.cb = sizeof(si);
            PROCESS_INFORMATION pi{};
            std::vector<wchar_t> cmdBuf(cmd.begin(), cmd.end());
            cmdBuf.push_back(L'\0');
            const BOOL okSpawn = CreateProcessW(nullptr, cmdBuf.data(), nullptr, nullptr, FALSE,
                                                CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi);
            CHECK(okSpawn != FALSE);
            if (okSpawn) {
                WaitForSingleObject(pi.hProcess, 15000);
                DWORD exitCode = 999;
                GetExitCodeProcess(pi.hProcess, &exitCode);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                CHECK(exitCode == 0u);
            }
            av::TextPack cliPack;
            CHECK(cliPack.loadBinary(tmpOut));
            CHECK(cliPack.loadedVersion() == 2u);
            CHECK(cliPack.loadedBrand() == "By LivingPrism");
            CHECK(std::string(cliPack.findLabelText(0x52F60F96u)) == shapedLbl1);
            const auto cliBytes = readWholeFileBytes(tmpOut);
            const std::string cliStr(reinterpret_cast<const char*>(cliBytes.data()), cliBytes.size());
            CHECK(cliStr.find(shapedLbl1) == std::string::npos);

            DeleteFileW(tmpLbl.c_str());
            DeleteFileW(tmpOut.c_str());
        }
    }

    DeleteFileW(tamperPath.c_str());
    DeleteFileW(v2Path.c_str());
    DeleteFileW(v1Path.c_str());
}

// ---- 15. Layer-2 On-Demand RAM Encryption, MT Stress & Host Challenge-Response Binding --------
uint32_t __cdecl mockBadMacHandshake(const uint8_t nonce16[16], uint8_t outMac32[32]) {
    av::crypto::computeHostHandshakeResponse(nonce16, outMac32);
    outMac32[17] ^= 0x01u;  // Flip 1 bit in HMAC response
    return 1u;
}

uint32_t __cdecl mockFailZeroHandshake(const uint8_t nonce16[16], uint8_t outMac32[32]) {
    av::crypto::computeHostHandshakeResponse(nonce16, outMac32);
    return 0u;  // Explicit refusal return code
}

std::atomic<int> g_countingHandshakeCalls{0};
uint32_t __cdecl mockCountingHandshake(const uint8_t nonce16[16], uint8_t outMac32[32]) {
    g_countingHandshakeCalls.fetch_add(1, std::memory_order_relaxed);
    return av::crypto::computeHostHandshakeResponse(nonce16, outMac32);
}

bool isValidUtf8Strict(std::string_view s) {
    const std::vector<uint32_t> cps = av::shaper::utf8ToUtf32(s);
    if (cps.empty() && !s.empty()) return false;
    for (uint32_t cp : cps) {
        if (cp == 0xFFFDu) return false;
    }
    return true;
}

void testLayer2RamEncryptionAndHostBinding() {
    // 1. Random-access chacha20XorAtOffset exact byte equivalence across 64-byte block boundaries
    {
        uint8_t key[32]{};
        for (uint8_t i = 0u; i < 32u; ++i) key[i] = static_cast<uint8_t>(i * 7u + 3u);
        const uint8_t nonce[12] = {0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC};
        std::vector<uint8_t> plain(300u);
        for (size_t i = 0u; i < plain.size(); ++i) plain[i] = static_cast<uint8_t>((i * 31u + 17u) & 0xFFu);

        std::vector<uint8_t> cipher = plain;
        av::crypto::chacha20Xor(key, 0x10000000u, nonce, cipher.data(), cipher.size());

        struct Slice { size_t off; size_t len; };
        const Slice slices[] = {{0, 13}, {63, 2}, {61, 70}, {128, 64}, {191, 1}, {200, 100}};
        for (const Slice& sl : slices) {
            std::vector<uint8_t> dec(sl.len, 0u);
            av::crypto::chacha20XorAtOffset(key, 0x10000000u, nonce, sl.off,
                                            cipher.data() + sl.off, dec.data(), sl.len);
            CHECK(std::memcmp(dec.data(), plain.data() + sl.off, sl.len) == 0);
        }

        // Defensive 32-bit block-counter overflow guard: MUST NOT wrap counter to 0!
        uint8_t wrapBuf[128];
        std::memset(wrapBuf, 0x5Au, sizeof(wrapBuf));
        av::crypto::chacha20Xor(key, 0xFFFFFFFFu, nonce, wrapBuf, sizeof(wrapBuf));
        bool untouched = true;
        for (uint8_t b : wrapBuf) if (b != 0x5Au) untouched = false;
        CHECK(untouched);

        uint8_t wrapOut[16];
        std::memset(wrapOut, 0xA5u, sizeof(wrapOut));
        av::crypto::chacha20XorAtOffset(key, 0xFFFFFFFFu, nonce, 64u, wrapBuf, wrapOut, sizeof(wrapOut));
        bool untouchedOff = true;
        for (uint8_t b : wrapOut) if (b != 0xA5u) untouchedOff = false;
        CHECK(untouchedOff);
    }

    // 2. On-Demand Per-String RAM Decryption: 150 Arabic labels + 80 Arabic subtitles stay 100% encrypted in RAM!
    const std::wstring ramPath  = avTestTempPath(L"av_test_l2_ram.bin");
    const std::wstring hostPath = avTestTempPath(L"av_test_l2_host.bin");
    DeleteFileW(ramPath.c_str());
    DeleteFileW(hostPath.c_str());

    av::TextPack src150;
    src150.setShapingMode(av::shaper::ShapingMode::VisualRtl);
    std::vector<uint32_t>    hashes150;
    std::vector<std::string> expected150;
    for (uint32_t i = 0u; i < 150u; ++i) {
        const uint32_t h = 0x50000001u + i;
        const std::string ar = "قائمة ليونيدا الذهبية رقم " + std::to_string(i + 100u);
        src150.addLabel(h, ar, av::shaper::ShapingMode::VisualRtl);
        hashes150.push_back(h);
        expected150.push_back(av::shaper::shapeVisualRtlUtf8(ar));
    }
    std::vector<std::string> subKeys80;
    std::vector<std::string> subExp80;
    for (uint32_t j = 0u; j < 80u; ++j) {
        const std::string en = "Subtitle line number " + std::to_string(j + 1u);
        const std::string ar = "ترجمة حوار حجازية رقم " + std::to_string(j + 200u);
        src150.addSubtitle(en, ar, av::shaper::ShapingMode::VisualRtl);
        subKeys80.push_back(en);
        subExp80.push_back(av::shaper::shapeVisualRtlUtf8(ar));
    }
    src150.finalize();
    CHECK(src150.saveBinaryEncrypted(ramPath, "By LivingPrism", false));
    CHECK(src150.saveBinaryEncrypted(hostPath, "By LivingPrism", true));

    av::TextPack ramPack;
    CHECK(ramPack.loadBinary(ramPath));
    CHECK(ramPack.isRamEncrypted());
    CHECK(!ramPack.isHostBound());
    CHECK(ramPack.labelCount() == 150u);
    CHECK(ramPack.subtitleCount() == 80u);
    CHECK(ramPack.encryptedArenaBytes() > 4000u);
    CHECK(ramPack.onDemandDecryptCount() == 0ull);

    // Scan encArena_ directly in RAM: MUST find 0 plaintext Arabic strings out of 150 labels + 80 subtitles!
    const std::string encRamView(reinterpret_cast<const char*>(ramPack.encryptedArenaData()),
                                 ramPack.encryptedArenaBytes());
    size_t ramPlaintextHits = 0u;
    for (const std::string& s : expected150) {
        if (encRamView.find(s) != std::string::npos) ++ramPlaintextHits;
    }
    for (const std::string& s : subExp80) {
        if (encRamView.find(s) != std::string::npos) ++ramPlaintextHits;
    }
    CHECK(ramPlaintextHits == 0u);

    // Look up ONLY label #42 -> exactly 1 ChaCha20 decrypt; 50 repeat lookups hit hot cache (0 extra decrypts)!
    const av::SyntheticTextEntry* e42 = ramPack.findLabelEntry(hashes150[42]);
    CHECK(e42 != nullptr && e42->utf8Text != nullptr);
    CHECK(std::string(e42->utf8Text) == expected150[42]);
    CHECK(ramPack.onDemandDecryptCount() == 1ull);
    for (int r = 0; r < 50; ++r) {
        const char* p = ramPack.findLabelText(hashes150[42]);
        CHECK(p != nullptr && std::string(p) == expected150[42]);
    }
    CHECK(ramPack.onDemandDecryptCount() == 1ull);

    // Non-existent hash returns nullptr without decrypting anything
    CHECK(ramPack.findLabelEntry(0xDEAD1234u) == nullptr);
    CHECK(ramPack.onDemandDecryptCount() == 1ull);

    // Test all 80 subtitles (exceeds 64-slot HotSubCache -> exercises subtitle FIFO eviction + Knuth erase!)
    for (size_t j = 0u; j < 80u; ++j) {
        const char* sp = ramPack.findSubtitleExact(subKeys80[j]);
        CHECK(sp != nullptr && std::string(sp) == subExp80[j]);
    }
    // Re-query evicted subtitle #0 -> cleanly re-decrypts!
    CHECK(std::string(ramPack.findSubtitleExact(subKeys80[0])) == subExp80[0]);

    // Layering a user TSV override on top of AVPK v2 MUST NOT decrypt encArena_!
    ramPack.unfinalizeForOverride();
    ramPack.loadLabelsTsvText("0x50000001\tتعديل مخصص\n0x59990001\tإضافة مخصصة\n",
                              ramPack.shapingMode(), false);
    ramPack.finalize();
    CHECK(ramPack.isRamEncrypted());
    CHECK(ramPack.labelCount() == 151u);  // 150 encrypted + 1 new unique override
    CHECK(std::string(ramPack.findLabelText(0x50000001u)) == av::shaper::shapeVisualRtlUtf8("تعديل مخصص"));
    CHECK(std::string(ramPack.findLabelText(0x59990001u)) == av::shaper::shapeVisualRtlUtf8("إضافة مخصصة"));
    CHECK(std::string(ramPack.findLabelText(hashes150[99])) == expected150[99]);

    // 3. 1,200-label (> 1,024-slot ring) FIFO Eviction + 4-Thread Concurrent Stress Test
    const std::wstring mtPath = avTestTempPath(L"av_test_l2_mt.bin");
    DeleteFileW(mtPath.c_str());
    {
        av::TextPack bigSrc;
        bigSrc.setShapingMode(av::shaper::ShapingMode::VisualRtl);
        std::vector<uint32_t>    h1200;
        std::vector<std::string> exp1200;
        h1200.reserve(1200u);
        exp1200.reserve(1200u);
        for (uint32_t i = 0u; i < 1200u; ++i) {
            const uint32_t h = 0x60000001u + i;
            const std::string ar = "عنصر تجريبي " + std::to_string(i);
            bigSrc.addLabel(h, ar, av::shaper::ShapingMode::VisualRtl);
            h1200.push_back(h);
            exp1200.push_back(av::shaper::shapeVisualRtlUtf8(ar));
        }
        bigSrc.finalize();
        CHECK(bigSrc.saveBinaryEncrypted(mtPath, "By LivingPrism", false));

        av::TextPack mtPack;
        CHECK(mtPack.loadBinary(mtPath));
        CHECK(mtPack.isRamEncrypted() && mtPack.labelCount() == 1200u);

        // 3a. 4 concurrent reader threads hammering a 256-label working set (cold misses + warm shared hits)
        std::atomic<int> mtErrors{0};
        std::vector<std::thread> threads;
        for (int t = 0; t < 4; ++t) {
            threads.emplace_back([&, t]() {
                for (int round = 0; round < 10; ++round) {
                    for (uint32_t i = 0u; i < 256u; ++i) {
                        const uint32_t idx = (i + static_cast<uint32_t>(t * 37 + round * 13)) & 255u;
                        const av::SyntheticTextEntry* e = mtPack.findLabelEntry(h1200[idx]);
                        if (!e || !e->utf8Text || std::string(e->utf8Text) != exp1200[idx]) {
                            mtErrors.fetch_add(1, std::memory_order_relaxed);
                        }
                    }
                }
            });
        }
        for (std::thread& th : threads) th.join();
        CHECK(mtErrors.load() == 0);

        // 3b. Clock (Second-Chance) hot-label retention + full sweep across ALL 1,200 labels!
        // Keep h1200[0] hot while sweeping cold entries -> h1200[0] stays resident (0 extra decrypts for it).
        for (uint32_t i = 0u; i < 1200u; ++i) {
            if ((i & 31u) == 0u) {
                const char* hot = mtPack.findLabelText(h1200[0]);
                CHECK(hot != nullptr && std::string(hot) == exp1200[0]);
            }
            const char* p = mtPack.findLabelText(h1200[i]);
            CHECK(p != nullptr && std::string(p) == exp1200[i]);
        }
        const uint64_t beforeHotCheck = mtPack.onDemandDecryptCount();
        CHECK(std::string(mtPack.findLabelText(h1200[0])) == exp1200[0]);
        CHECK(mtPack.onDemandDecryptCount() == beforeHotCheck);  // Clock kept hot label resident!

        // Re-verify evicted cold labels cleanly re-decrypt!
        for (uint32_t i = 1u; i < 200u; ++i) {
            const char* p = mtPack.findLabelText(h1200[i]);
            CHECK(p != nullptr && std::string(p) == exp1200[i]);
        }

        // 3c. Tightened 4-thread concurrent eviction stress across ALL 1,200 labels:
        //     Quarantine + atomic_ref publish guarantees ZERO torn/mid-wipe/invalid-UTF8 reads!
        const std::unordered_set<std::string> validSet(exp1200.begin(), exp1200.end());
        using GetRecFn = uint8_t (__fastcall*)(const av::SyntheticTextEntry*, uint32_t, uint8_t*);
        threads.clear();
        for (int t = 0; t < 4; ++t) {
            threads.emplace_back([&, t]() {
                for (uint32_t i = 0u; i < 600u; ++i) {
                    const uint32_t idx = (i * 7u + static_cast<uint32_t>(t * 293u)) % 1200u;
                    const av::SyntheticTextEntry* e = mtPack.findLabelEntry(h1200[idx]);
                    if (!e || !e->vtable) {
                        mtErrors.fetch_add(1, std::memory_order_relaxed);
                        continue;
                    }
                    alignas(16) uint8_t rec[32]{};
                    auto getRec = reinterpret_cast<GetRecFn>(e->vtable[1]);
                    if (!getRec || getRec(e, 0u, rec) == 0u) {
                        mtErrors.fetch_add(1, std::memory_order_relaxed);
                        continue;
                    }
                    const char* txt = *reinterpret_cast<const char* const*>(rec + 0x18);
                    if (!txt) {
                        mtErrors.fetch_add(1, std::memory_order_relaxed);
                        continue;
                    }
                    const std::string got(txt);
                    if (got.empty() || !isValidUtf8Strict(got) || validSet.find(got) == validSet.end()) {
                        mtErrors.fetch_add(1, std::memory_order_relaxed);
                    }
                }
            });
        }
        for (std::thread& th : threads) th.join();
        CHECK(mtErrors.load() == 0);
        // Post-stress integrity check: every single label resolves cleanly!
        for (uint32_t i = 0u; i < 1200u; i += 17u) {
            const char* p = mtPack.findLabelText(h1200[i]);
            CHECK(p != nullptr && std::string(p) == exp1200[i]);
        }
    }
    DeleteFileW(mtPath.c_str());

    // 3d. Lossless > 1,200-Byte Overflow String Round-Trip (with inline ~INPUT_CONTEXT~ RAGE tags)
    //     + Lock-holding formatSubtitleMatch() verification on encrypted AVPK v2 pack!
    const std::wstring bigStrPath = avTestTempPath(L"av_test_l2_bigstr.bin");
    DeleteFileW(bigStrPath.c_str());
    {
        std::string longTutorial = "اضغط ~INPUT_CONTEXT~ للتفاعل مع النظام المتقدم في مدينة فايس سيتي ";
        for (int k = 0; k < 14; ++k) {
            longTutorial += "واستمر بالضغط على ~INPUT_SPRINT~ للركض السريع وتجاوز العقبات بأمان تام ";
        }
        longTutorial += "ثم اضغط ~INPUT_CONTEXT~ للتأكيد النهائي.";
        const std::string expectedLong = av::shaper::shapeVisualRtlUtf8(longTutorial);
        CHECK(expectedLong.size() > 1200u);

        av::TextPack bigStrSrc;
        bigStrSrc.setShapingMode(av::shaper::ShapingMode::VisualRtl);
        bigStrSrc.addLabel(0x77770001u, longTutorial, av::shaper::ShapingMode::VisualRtl);
        bigStrSrc.addSubtitle("Long tutorial subtitle", longTutorial, av::shaper::ShapingMode::VisualRtl);
        bigStrSrc.addSpeakerName("Jason", "جيسون", av::shaper::ShapingMode::VisualRtl);
        bigStrSrc.addSubtitle("Watch out!", "انتبه!", av::shaper::ShapingMode::VisualRtl);
        bigStrSrc.finalize();
        CHECK(bigStrSrc.saveBinaryEncrypted(bigStrPath, "By LivingPrism", false));

        av::TextPack bigStrPack;
        CHECK(bigStrPack.loadBinary(bigStrPath));
        CHECK(bigStrPack.isRamEncrypted());
        const char* gotLbl = bigStrPack.findLabelText(0x77770001u);
        CHECK(gotLbl != nullptr && std::string(gotLbl).size() > 1200u);
        CHECK(std::string(gotLbl) == expectedLong);
        CHECK(std::string(gotLbl).find("~INPUT_CONTEXT~") != std::string::npos);

        const char* gotSub = bigStrPack.findSubtitleExact("Long tutorial subtitle");
        CHECK(gotSub != nullptr && std::string(gotSub).size() > 1200u);
        CHECK(std::string(gotSub) == expectedLong);

        // Speaker-prefixed formatSubtitleMatch on encrypted AVPK v2 (lock-holding copy helpers)
        char fmtBuf[256]{};
        CHECK(bigStrPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Watch out!", fmtBuf, sizeof(fmtBuf)));
        CHECK(std::string(fmtBuf) ==
              (av::shaper::shapeVisualRtlUtf8("انتبه!") + " ~HC_0xFFAA00~:" + av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~"));
    }
    DeleteFileW(bigStrPath.c_str());

    // 4. Host Challenge-Response Binding (--bind-host / kFlagHostBound) Verification
    {
        // 4a. Direct verifyHostBinding / verifyHostHandshakeFn unit tests
        CHECK(av::crypto::verifyHostBinding(nullptr, false));
        CHECK(!av::crypto::verifyHostBinding(nullptr, true));  // av_tests.exe does not export livingprism_pack_handshake
        CHECK(!av::crypto::verifyHostHandshakeFn(nullptr));
        CHECK(!av::crypto::verifyHostHandshakeFn(&mockBadMacHandshake));
        CHECK(!av::crypto::verifyHostHandshakeFn(&mockFailZeroHandshake));
        CHECK(av::crypto::verifyHostHandshakeFn(&av::crypto::computeHostHandshakeResponse));

        // 4b. Host-bound pack MUST FAIL CLOSED when host export is absent or returns wrong MAC/0!
        av::TextPack pFail1, pFail2, pFail3;
        CHECK(!pFail1.loadBinary(hostPath, nullptr));
        CHECK(!pFail2.loadBinary(hostPath, &mockBadMacHandshake));
        CHECK(!pFail3.loadBinary(hostPath, &mockFailZeroHandshake));

        // 4c. Stripping kFlagHostBound bit OR tampering MAC MUST FAIL CLOSED BEFORE calling handshake!
        std::vector<uint8_t> stripped = readWholeFileBytes(hostPath);
        CHECK(stripped.size() > 0x70u);
        CHECK((stripped[0x08u] & 0x02u) != 0u);  // kFlagHostBound is set
        stripped[0x08u] &= static_cast<uint8_t>(~0x02u);
        const std::wstring stripPath = avTestTempPath(L"av_test_l2_strip.bin");
        CHECK(writeWholeFileBytes(stripPath, stripped));
        av::TextPack pStripped;
        CHECK(!pStripped.loadBinary(stripPath, nullptr));
        DeleteFileW(stripPath.c_str());

        // MAC-tampered host-bound pack MUST reject BEFORE invoking host handshake callback!
        std::vector<uint8_t> badMacHost = readWholeFileBytes(hostPath);
        badMacHost[0x50u] ^= 0x01u;
        const std::wstring badMacHostPath = avTestTempPath(L"av_test_l2_badmachost.bin");
        CHECK(writeWholeFileBytes(badMacHostPath, badMacHost));
        g_countingHandshakeCalls.store(0, std::memory_order_relaxed);
        av::TextPack pBadMacHost;
        CHECK(!pBadMacHost.loadBinary(badMacHostPath, &mockCountingHandshake));
        CHECK(g_countingHandshakeCalls.load(std::memory_order_relaxed) == 0);
        DeleteFileW(badMacHostPath.c_str());

        // 4d. Host-bound pack SUCCEEDS with valid LivingPrism challenge-response callback!
        av::TextPack pOk;
        CHECK(pOk.loadBinary(hostPath, &av::crypto::computeHostHandshakeResponse));
        CHECK(pOk.isRamEncrypted() && pOk.isHostBound());
        CHECK(pOk.loadedVersion() == 2u && pOk.loadedBrand() == "By LivingPrism");
        CHECK(std::string(pOk.findLabelText(hashes150[7])) == expected150[7]);
    }

    // 5. End-to-end avpack_builder.exe --bind-host CLI test
    wchar_t exePath[MAX_PATH]{};
    const DWORD len = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    if (len > 0 && len < MAX_PATH) {
        std::wstring dir(exePath, len);
        const size_t slash = dir.find_last_of(L"\\/");
        dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);
        const std::wstring builderExe = dir + L"avpack_builder.exe";
        if (GetFileAttributesW(builderExe.c_str()) != INVALID_FILE_ATTRIBUTES) {
            const std::wstring tmpLbl = dir + L"_avpack_hb_lbl.tsv";
            const std::wstring tmpOut = dir + L"_avpack_hb_out.bin";
            DeleteFileW(tmpLbl.c_str());
            DeleteFileW(tmpOut.c_str());
            {
                std::ofstream lf(tmpLbl, std::ios::binary | std::ios::trunc);
                lf << "0x52F60F96\tاختيار الحساب\t0xDB982272\n";
            }
            std::wstring cmd = L"\"" + builderExe + L"\" --labels \"" + tmpLbl +
                               L"\" --encrypt --bind-host --brand \"By LivingPrism\" --out \"" + tmpOut + L"\"";
            STARTUPINFOW si{};
            si.cb = sizeof(si);
            PROCESS_INFORMATION pi{};
            std::vector<wchar_t> cmdBuf(cmd.begin(), cmd.end());
            cmdBuf.push_back(L'\0');
            const BOOL okSpawn = CreateProcessW(nullptr, cmdBuf.data(), nullptr, nullptr, FALSE,
                                                CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi);
            CHECK(okSpawn != FALSE);
            if (okSpawn) {
                WaitForSingleObject(pi.hProcess, 15000);
                DWORD exitCode = 999;
                GetExitCodeProcess(pi.hProcess, &exitCode);
                CloseHandle(pi.hThread);
                CloseHandle(pi.hProcess);
                CHECK(exitCode == 0u);
            }
            av::TextPack hbFail, hbPass;
            CHECK(!hbFail.loadBinary(tmpOut, nullptr));
            CHECK(hbPass.loadBinary(tmpOut, &av::crypto::computeHostHandshakeResponse));
            CHECK(hbPass.isHostBound() && hbPass.isRamEncrypted());
            CHECK(std::string(hbPass.findLabelText(0x52F60F96u)) == av::shaper::shapeVisualRtlUtf8("اختيار الحساب"));

            DeleteFileW(tmpLbl.c_str());
            DeleteFileW(tmpOut.c_str());
        }
    }

    DeleteFileW(ramPath.c_str());
    DeleteFileW(hostPath.c_str());
}

// ---- 16. v0.5.0 Substitutions.zmt Resolution Fallback, kSubRingCap=2048 & Tag Preservation ----
namespace sub_mock {

uint32_t g_callCount = 0u;
uint32_t g_lastCondMask = 0u;

void __fastcall mockResolveSub(uint32_t* outResolved, uint32_t labelHash, const uint32_t* condMaskPtr) {
    ++g_callCount;
    g_lastCondMask = condMaskPtr ? *condMaskPtr : 0u;
    *outResolved = labelHash;
    // Bit 0x10 -> PS5/KB substitution: base 0x11111111 -> 0x22222222; base 0x33333333 -> 0x44444444;
    // base 0x55555555 -> 0x66666666 (untranslated target -> must fall back to base!)
    if ((g_lastCondMask & 0x10u) != 0u) {
        if (labelHash == 0x11111111u) *outResolved = 0x22222222u;
        else if (labelHash == 0x33333333u) *outResolved = 0x44444444u;
        else if (labelHash == 0x55555555u) *outResolved = 0x66666666u;
    }
}

void __fastcall mockResolveCrash(uint32_t* /*outResolved*/, uint32_t /*labelHash*/, const uint32_t* /*condMaskPtr*/) {
    volatile uint32_t* bad = nullptr;
    *bad = 0xDEADu;  // Trigger AV to verify SEH guard falls back cleanly!
}

}  // namespace sub_mock

void testSubstitutionsAndSubRingCap() {
    // 1. Verify v0.5.0 kSubRingCap raised from 1024 -> 2048 and verified prologue constant
    static_assert(av::hooks::kSubRingCap == 2048u);
    CHECK(av::hooks::kSubRingCap == 2048u);
    CHECK(av::hooks::kPrologueResolveSubstitution[0] == 0x56u);
    CHECK(av::hooks::kPrologueResolveSubstitution[15] == 0x11u);

    // 2. Build TextPack covering substituted vs direct hashes
    av::TextPack pack;
    pack.setShapingMode(av::shaper::ShapingMode::VisualRtl);
    pack.addLabel(0x11111111u, "اضغط X للبدء", av::shaper::ShapingMode::VisualRtl);
    pack.addLabel(0x22222222u, "اضغط Enter للبدء", av::shaper::ShapingMode::VisualRtl);
    pack.addLabel(0x44444444u, "نص بديل مترجم فقط", av::shaper::ShapingMode::VisualRtl);
    pack.addLabel(0x55555555u, "نص أساسي احتياطي", av::shaper::ShapingMode::VisualRtl);
    pack.addSpeakerName("Cal Hampton", "كال هامبتون", av::shaper::ShapingMode::VisualRtl);

    // Long Arabic subtitle (> 1024 bytes when shaped in UTF-8, < 2048 bytes) with preserved RAGE tags!
    const std::string longEn = "Long cinematic dialogue test line for kSubRingCap 2048.";
    std::string longAr;
    for (int k = 0; k < 7; ++k) {
        if (k > 0) longAr += " ";
        longAr += "هذا حوار سينمائي طويل لاختبار سعة المخزن المؤقت للترجمة العربية دون أي اقتطاع";
    }
    longAr += " ~r~تحذير~s~ ~1~";
    pack.addSubtitle(longEn, longAr, av::shaper::ShapingMode::VisualRtl, false, 50u);
    pack.finalize();

    const uint32_t condActive = 0x10u;
    const uint32_t condOff    = 0x00u;
    uint32_t resolvedOut = 0u;

    // Case A: exactHash == 0, both base & substituted exist -> substituted translation MUST win!
    sub_mock::g_callCount = 0u;
    const av::SyntheticTextEntry* hitA = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 0u, &sub_mock::mockResolveSub, &condActive, &resolvedOut);
    CHECK(hitA != nullptr && hitA->hash == 0x22222222u);
    CHECK(resolvedOut == 0x22222222u && sub_mock::g_callCount == 1u && sub_mock::g_lastCondMask == 0x10u);

    // Case B: exactHash == 0, ONLY substituted hash exists in pack -> MUST hit substituted hash!
    const av::SyntheticTextEntry* hitB = av::hooks::lookupLabelWithSubstitution(
        pack, 0x33333333u, 0u, &sub_mock::mockResolveSub, &condActive, &resolvedOut);
    CHECK(hitB != nullptr && hitB->hash == 0x44444444u && resolvedOut == 0x44444444u);

    // Case C: exactHash == 0, substituted hash NOT in pack, base hash IS in pack -> MUST fall back to base!
    const av::SyntheticTextEntry* hitC = av::hooks::lookupLabelWithSubstitution(
        pack, 0x55555555u, 0u, &sub_mock::mockResolveSub, &condActive, &resolvedOut);
    CHECK(hitC != nullptr && hitC->hash == 0x55555555u && resolvedOut == 0x66666666u);

    // Case D: exactHash == 1 -> MUST NOT invoke substitution resolver; returns direct base hash!
    const uint32_t callsBeforeExact = sub_mock::g_callCount;
    const av::SyntheticTextEntry* hitD = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 1u, &sub_mock::mockResolveSub, &condActive, &resolvedOut);
    CHECK(hitD != nullptr && hitD->hash == 0x11111111u && resolvedOut == 0x11111111u);
    CHECK(sub_mock::g_callCount == callsBeforeExact);

    // Case E: condMask inactive OR resolveFn == nullptr (graceful fallback on unknown game version)
    const av::SyntheticTextEntry* hitE1 = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 0u, &sub_mock::mockResolveSub, &condOff, &resolvedOut);
    CHECK(hitE1 != nullptr && hitE1->hash == 0x11111111u && resolvedOut == 0x11111111u);
    const av::SyntheticTextEntry* hitE2 = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 0u, nullptr, nullptr, &resolvedOut);
    CHECK(hitE2 != nullptr && hitE2->hash == 0x11111111u && resolvedOut == 0x11111111u);

    // Case F: SEH safety when resolver faults or condMaskPtr is invalid -> zero crash, graceful fallback!
    const av::SyntheticTextEntry* hitF1 = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 0u, &sub_mock::mockResolveCrash, &condActive, &resolvedOut);
    CHECK(hitF1 != nullptr && hitF1->hash == 0x11111111u && resolvedOut == 0x11111111u);
    const av::SyntheticTextEntry* hitF2 = av::hooks::lookupLabelWithSubstitution(
        pack, 0x11111111u, 0u, &sub_mock::mockResolveSub, reinterpret_cast<const uint32_t*>(0x10u), &resolvedOut);
    CHECK(hitF2 != nullptr && hitF2->hash == 0x11111111u && resolvedOut == 0x11111111u);

    // 3. Long speaker-prefixed subtitle (>1024B UTF-8) fits cleanly in kSubRingCap (2048B) without truncation
    //    and preserves ~HC_0x...~, ~r~, ~s~, ~1~ tags verbatim!
    char subOut[av::hooks::kSubRingCap]{};
    const std::string rawSub = "~HC_0xFFCC00~Cal Hampton:~s~ " + longEn;
    CHECK(pack.formatSubtitleMatch(rawSub, subOut, sizeof(subOut)));
    const std::string formatted(subOut);
    CHECK(formatted.size() > 1024u && formatted.size() < av::hooks::kSubRingCap);
    CHECK(formatted.find("~HC_0xFFCC00~:") != std::string::npos);
    CHECK(formatted.find("~r~") != std::string::npos);
    CHECK(formatted.find("~s~") != std::string::npos);
    CHECK(formatted.find("~1~") != std::string::npos);
    CHECK(av::shaper::containsArabic(formatted));

    // 4. Real-pack smoke check (when compiled arabic_pack.bin > 10 MB sits beside av_tests.exe or in parent build dir):
    //    verifies host-bound AVPK v2 load time (< 500ms target), speaker decrypt, UI label decrypt,
    //    lossless HotBuf::overflow decryption, v0.5.1 ~sl:/~t~ logical chunk order, and split subtitle chunks!
    wchar_t exePath[MAX_PATH]{};
    const DWORD exeLen = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    if (exeLen > 0 && exeLen < MAX_PATH) {
        std::wstring dir(exePath, exeLen);
        const size_t slash = dir.find_last_of(L"\\/");
        dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);
        std::wstring realPackPath = dir + L"arabic_pack.bin";
        WIN32_FILE_ATTRIBUTE_DATA fad{};
        if (!GetFileAttributesExW(realPackPath.c_str(), GetFileExInfoStandard, &fad)) {
            realPackPath = dir + L"..\\arabic_pack.bin";
        }
        if (GetFileAttributesExW(realPackPath.c_str(), GetFileExInfoStandard, &fad)) {
            const uint64_t fsz = (static_cast<uint64_t>(fad.nFileSizeHigh) << 32) | fad.nFileSizeLow;
            if (fsz > (10ull << 20)) {
                av::TextPack realPackNoHost;
                CHECK(!realPackNoHost.loadBinary(realPackPath, nullptr));  // Host-bound MUST fail without handshake

                av::TextPack realPack;
                const uint64_t t0 = GetTickCount64();
                CHECK(realPack.loadBinary(realPackPath, &av::crypto::computeHostHandshakeResponse));
                const uint64_t loadMs = GetTickCount64() - t0;
                std::printf("  [RealPack] loaded %zu labels, %zu subtitles (%llu B) in %llu ms\n",
                            realPack.labelCount(), realPack.subtitleCount(),
                            static_cast<unsigned long long>(fsz),
                            static_cast<unsigned long long>(loadMs));
                CHECK(loadMs < 500ull);
                CHECK(realPack.labelCount() >= 352463u);
                CHECK(realPack.subtitleCount() >= 230000u);
                CHECK(fsz < (40ull << 20));  // < 40 MiB target (even with 234k+ subtitles via arena interning!)

                // Verify speaker name, prio-10 UI label, >1KB long 0xDB982272 doc, and LP GFX native UI label!
                const char* calSpk = realPack.findLabelText(av::joaatLower("Cal Hampton"));
                CHECK(calSpk != nullptr && av::shaper::containsArabic(calSpk));
                const char* vipLbl = realPack.findLabelText(0x34D068A6u);
                CHECK(vipLbl != nullptr && av::shaper::containsArabic(vipLbl));
                const char* longDoc = realPack.findLabelText(0x027F5FA8u);
                CHECK(longDoc != nullptr && std::strlen(longDoc) > 2000u && av::shaper::containsArabic(longDoc));
                const char* lpGfx = realPack.findLabelText(0xD3A0C438u);
                CHECK(lpGfx != nullptr && std::string(lpGfx) == av::shaper::shapeVisualRtlUtf8("الرسوميات"));

                // Verify v0.5.1 real ~sl: timed dialogue label has ZERO reversal across ~sl: chunks!
                const char* slLbl = realPack.findLabelText(0x763451F2u);
                CHECK(slLbl != nullptr);
                if (slLbl) {
                    const std::string slStr(slLbl);
                    CHECK(slStr.rfind("~sl:0:3.36~", 0) == 0u);  // Leading ~sl: intact at index 0!
                    const size_t sl2 = slStr.find("~sl:0.1~");
                    CHECK(sl2 != std::string::npos && sl2 > 11u && sl2 + 8u < slStr.size());
                    CHECK(av::shaper::containsArabic(slStr.substr(11u, sl2 - 11u)));
                    CHECK(av::shaper::containsArabic(slStr.substr(sl2 + 8u)));
                }

                // Verify v0.5.1 real ~t~ speech label preserves ~t~ at index 0 with NO spurious ~s~!
                const char* tLbl = realPack.findLabelText(0x125B2622u);
                CHECK(tLbl != nullptr);
                if (tLbl) {
                    const std::string tStr(tLbl);
                    CHECK(tStr.rfind("~t~", 0) == 0u);
                    CHECK(tStr.find("~s~") == std::string::npos);
                    CHECK(av::shaper::containsArabic(tStr));
                }

                // Verify v0.5.1 split ~sl: dialogue chunks match directly in hkSubtitleCtor lookup!
                const char* chunk1 = realPack.findSubtitleExact("Well la-de-da!");
                CHECK(chunk1 != nullptr && av::shaper::containsArabic(chunk1));
                const char* chunk2 = realPack.findSubtitleExact("fuck I'll do anything.");
                CHECK(chunk2 != nullptr && av::shaper::containsArabic(chunk2));
            }
        }
    }
}

// ---- 17. v0.5.1 Speech Chunk Boundaries, FindEntry Handles, Speaker Limits & Full/Delta Dumper --
namespace handle_mock {

uint32_t  g_releaseCalls    = 0u;
uint32_t  g_assignCalls     = 0u;
uint32_t  g_addRefCalls     = 0u;
uint64_t* g_lastHandlePtr   = nullptr;
uint64_t  g_lastReleasedVal = 0u;
uint64_t  g_lastAddedVal    = 0u;
uint32_t  g_lastAssignFlags = 0xDEADBEEFu;

void reset() {
    g_releaseCalls    = 0u;
    g_assignCalls     = 0u;
    g_addRefCalls     = 0u;
    g_lastHandlePtr   = nullptr;
    g_lastReleasedVal = 0u;
    g_lastAddedVal    = 0u;
    g_lastAssignFlags = 0xDEADBEEFu;
}

void __fastcall mockTableHandleRelease(uint64_t* handlePtr) {
    ++g_releaseCalls;
    g_lastHandlePtr   = handlePtr;
    g_lastReleasedVal = handlePtr ? *handlePtr : 0u;
    if (handlePtr) *handlePtr = 0xFFFFFFFF00000000ull;  // Mimics game Invalidate @ +0x009B31F0
}

void __fastcall mockTableHandleReleaseCrash(uint64_t* /*handlePtr*/) {
    volatile uint32_t* bad = nullptr;
    *bad = 0xBADu;
}

// Mirrors GTA VI 1.0.2.1 TableHandleAssign @ +0x009B30D0 exactly:
// no-op if *dst == newHandle; otherwise releases prior specific handle, writes *dst = newHandle,
// and AddRefs newHandle when specific.
uint8_t __fastcall mockTableHandleAssign(uint64_t* dst, uint64_t newHandle, uint32_t flags) {
    ++g_assignCalls;
    g_lastAssignFlags = flags;
    if (!dst) return 0u;
    const uint64_t oldHandle = *dst;
    if (oldHandle == newHandle) {
        return av::hooks::isValidTextTableHandle(oldHandle) ? 1u : 0u;
    }
    if (av::hooks::isSpecificTextTableHandle(oldHandle)) {
        mockTableHandleRelease(dst);
    } else {
        *dst = 0xFFFFFFFF00000000ull;
    }
    *dst = newHandle;
    if (av::hooks::isSpecificTextTableHandle(newHandle)) {
        ++g_addRefCalls;
        g_lastAddedVal = newHandle;
    }
    return av::hooks::isValidTextTableHandle(*dst) ? 1u : 0u;
}

uint8_t __fastcall mockTableHandleAssignCrash(uint64_t* /*dst*/, uint64_t /*newHandle*/, uint32_t /*flags*/) {
    volatile uint32_t* bad = nullptr;
    *bad = 0xBADu;
    return 0u;
}

uint8_t __fastcall mockTableHandleAssignClearThenCrash(uint64_t* dst, uint64_t /*newHandle*/, uint32_t /*flags*/) {
    if (dst) *dst = 0xFFFFFFFF00000000ull;
    volatile uint32_t* bad = nullptr;
    *bad = 0xBADu;
    return 0u;
}

}  // namespace handle_mock

void testV051RootCauseFixes() {
    // 17a. Hard speech chunk boundaries (~sl:...~, ~rp~, ~t~, ~z~) in shapeVisualRtlUtf8 & wrapRtlLogical
    {
        const std::string c1 = "مرحبا بك في ليونيدا";
        const std::string c2 = "انتبه للشرطة!";
        const std::string c3 = "تحرك الآن.";
        const std::string s1 = av::shaper::shapeVisualRtlUtf8(c1);
        const std::string s2 = av::shaper::shapeVisualRtlUtf8(c2);
        const std::string s3 = av::shaper::shapeVisualRtlUtf8(c3);

        // Multi-chunk ~sl:...~ dialogue MUST preserve exact logical tag order & emit NOTHING before leading ~sl:!
        const std::string timed = "~sl:0:1.97~" + c1 + "~sl:0.12~" + c2 + "~sl:0.35:2.4~" + c3;
        const std::string shapedTimed = av::shaper::shapeVisualRtlUtf8(timed);
        CHECK(shapedTimed == ("~sl:0:1.97~" + s1 + "~sl:0.12~" + s2 + "~sl:0.35:2.4~" + s3));
        CHECK(shapedTimed.rfind("~sl:0:1.97~", 0) == 0u);  // Zero text before first ~sl:!

        // Case-insensitive ~SL:...~, ~RP~, ~T~, ~Z~ all stay in exact logical position!
        const std::string mixedTags = "~SL:0:2.0~~T~" + c1 + "~rp~" + c2 + "~Z~" + c3;
        const std::string shapedMixed = av::shaper::shapeVisualRtlUtf8(mixedTags);
        CHECK(shapedMixed == ("~SL:0:2.0~~T~" + s1 + "~rp~" + s2 + "~Z~" + s3));
        CHECK(shapedMixed.rfind("~SL:0:2.0~", 0) == 0u);

        // ~t~ is NOT a color tag: must never emit spurious ~s~ reset or bleed across ~n~ line breaks!
        const std::string tOnly = "~t~بالإسبانية: يا حمار، ركّز!";
        const std::string shapedT = av::shaper::shapeVisualRtlUtf8(tOnly);
        CHECK(shapedT == ("~t~" + av::shaper::shapeVisualRtlUtf8("بالإسبانية: يا حمار، ركّز!")));
        CHECK(shapedT.find("~s~") == std::string::npos);

        const std::string tMultiline = "~t~" + c1 + "~n~" + c2;
        const std::string shapedTMulti = av::shaper::shapeVisualRtlUtf8(tMultiline);
        CHECK(shapedTMulti == ("~t~" + s1 + "~n~" + s2));
        CHECK(shapedTMulti.find("~s~") == std::string::npos);

        // Unclosed color tag inside chunk 1 does NOT bleed across ~sl: split into chunk 2!
        const std::string colorSplit = "~sl:0:1.0~~r~" + c1 + "~sl:0.5~" + c2;
        const std::string shapedColorSplit = av::shaper::shapeVisualRtlUtf8(colorSplit);
        CHECK(shapedColorSplit == ("~sl:0:1.0~~r~" + s1 + "~sl:0.5~" + s2));

        // Non-boundary tag starting with "rp" (real GTA VI tag ~rptinshpshftr~) is NOT misclassified as ~rp~!
        const std::string rpFalsePos = "نص قبل ~rptinshpshftr~ نص بعد";
        const std::string shapedRpFp = av::shaper::shapeVisualRtlUtf8(rpFalsePos);
        CHECK(shapedRpFp.find("~rptinshpshftr~") != std::string::npos);
        // Because ~rptinshpshftr~ is inline, "نص قبل" moves to visual RIGHT of tag!
        CHECK(shapedRpFp.find(av::shaper::shapeVisualRtlUtf8("نص قبل")) > shapedRpFp.find("~rptinshpshftr~"));

        // wrapRtlLogical preserves ~sl:, ~rp~, ~t~, ~z~ as hard chunk boundaries and wraps each chunk independently!
        const std::string longChunk1 = "السطر الأول من الحوار الطويل يظهر في الأعلى والسطر الثاني يظهر في الأسفل";
        const std::string longChunk2 = "هذه الجملة الثانية مستقلة تماما بعد الفاصل الزمني وتلتف لوحدها بشكل سليم";
        const std::string wrappedTimed = av::shaper::wrapRtlLogical(
            "~sl:0:4.5~" + longChunk1 + "~sl:0.2~" + longChunk2 + "~rp~~t~" + c1, 34u);
        CHECK(wrappedTimed.rfind("~sl:0:4.5~", 0) == 0u);
        const size_t sl2Pos = wrappedTimed.find("~sl:0.2~");
        const size_t rpPos  = wrappedTimed.find("~rp~~t~");
        CHECK(sl2Pos != std::string::npos && rpPos != std::string::npos && sl2Pos < rpPos);
        // Both chunk 1 and chunk 2 wrapped internally with ~n~
        CHECK(wrappedTimed.substr(10, sl2Pos - 10).find("~n~") != std::string::npos);
        CHECK(wrappedTimed.substr(sl2Pos + 8, rpPos - (sl2Pos + 8)).find("~n~") != std::string::npos);
        // Shaping the wrapped multi-chunk dialogue keeps exact chunk order & top-to-bottom line order!
        const std::string visWrappedTimed = av::shaper::shapeVisualRtlUtf8(wrappedTimed);
        CHECK(visWrappedTimed.rfind("~sl:0:4.5~", 0) == 0u);
        const size_t visSl2 = visWrappedTimed.find("~sl:0.2~");
        CHECK(visSl2 != std::string::npos);
        CHECK(visWrappedTimed.find(av::shaper::shapeVisualRtlUtf8("الأول")) < visSl2);
        CHECK(visWrappedTimed.find(av::shaper::shapeVisualRtlUtf8("الثانية")) > visSl2);
    }

    // 17b. hkFindEntry Handle Preservation & TableHandleAssign/Release (SEH-guarded)
    {
        CHECK(av::hooks::kPrologueTableHandleAssign[0] == 0x41u);
        CHECK(av::hooks::kPrologueTableHandleAssign[19] == 0xCFu);
        CHECK(av::hooks::kPrologueTableHandleRelease[0] == 0x56u);
        CHECK(av::hooks::kPrologueTableHandleRelease[17] == 0x04u);

        CHECK(!av::hooks::isValidTextTableHandle(0ull));
        CHECK(!av::hooks::isValidTextTableHandle(0xFFFFFFFF00000000ull));
        CHECK(!av::hooks::isValidTextTableHandle(0xFFFFFFFF12345678ull));
        CHECK(!av::hooks::isValidTextTableHandle(0x0000000100000000ull));
        CHECK(av::hooks::isValidTextTableHandle(av::kAnyTextTableId));
        CHECK(av::hooks::isValidTextTableHandle(0x0000000112345678ull));

        // Case 1: Valid caller *tableHandleInOut MUST be preserved; different prior *tableFoundOut
        //         MUST be swapped refcount-exact via TableHandleAssign (NEVER downgraded to kAnyTextTableId!).
        handle_mock::reset();
        uint64_t inOutValid = 0x0000000112345678ull;
        uint64_t foundPrior = 0x00000002AABBCCDDull;
        av::hooks::applyFindEntryHitHandles(&inOutValid, &foundPrior,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inOutValid == 0x0000000112345678ull);
        CHECK(foundPrior == 0x0000000112345678ull);
        CHECK(handle_mock::g_assignCalls == 1u);
        CHECK(handle_mock::g_lastAssignFlags == 0u);
        CHECK(handle_mock::g_releaseCalls == 1u);
        CHECK(handle_mock::g_lastHandlePtr == &foundPrior);
        CHECK(handle_mock::g_lastReleasedVal == 0x00000002AABBCCDDull);
        CHECK(handle_mock::g_addRefCalls == 1u);
        CHECK(handle_mock::g_lastAddedVal == 0x0000000112345678ull);

        // Case 2: Invalid *tableHandleInOut (low32==0 or high32==0xFFFFFFFF) with non-specific *tableFoundOut
        //         MUST be initialized to kAnyTextTableId with zero release/assign calls!
        uint64_t inOutZero = 0ull;
        uint64_t foundAny  = av::kAnyTextTableId;
        av::hooks::applyFindEntryHitHandles(&inOutZero, &foundAny,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inOutZero == av::kAnyTextTableId);
        CHECK(foundAny == av::kAnyTextTableId);
        CHECK(handle_mock::g_releaseCalls == 1u);
        CHECK(handle_mock::g_assignCalls == 1u);

        uint64_t inOutBadHi = 0xFFFFFFFF12345678ull;
        uint64_t foundInv   = 0xFFFFFFFF00000000ull;
        av::hooks::applyFindEntryHitHandles(&inOutBadHi, &foundInv,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inOutBadHi == av::kAnyTextTableId);
        CHECK(foundInv == av::kAnyTextTableId);
        CHECK(handle_mock::g_releaseCalls == 1u);
        CHECK(handle_mock::g_assignCalls == 1u);

        uint64_t inOutBadLo = 0x0000000500000000ull;
        av::hooks::applyFindEntryHitHandles(&inOutBadLo, nullptr,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inOutBadLo == av::kAnyTextTableId);

        // Case 3: SEH safety when caller passes null/invalid pointers or a faulting assignFn!
        uint64_t foundSpecificNoIn = 0x0000000399887766ull;
        av::hooks::applyFindEntryHitHandles(nullptr, &foundSpecificNoIn,
                                            &handle_mock::mockTableHandleReleaseCrash,
                                            &handle_mock::mockTableHandleAssignCrash);
        CHECK(foundSpecificNoIn == 0x0000000399887766ull);  // Existing specific handle preserved untouched!
        av::hooks::applyFindEntryHitHandles(reinterpret_cast<uint64_t*>(0x10u),
                                            reinterpret_cast<uint64_t*>(0x20u),
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
    }

    // 17c. formatSubtitleMatch Speaker Limits (closeTag <= 48, speaker <= 128B, case-insensitive :~S~) + Arena Interning
    {
        av::TextPack pack;
        pack.setShapingMode(av::shaper::ShapingMode::VisualRtl);
        const std::string longArabicSpk = av::shaper::shapeVisualRtlUtf8("ضابط العمليات الخاصة في شرطة فايس سيتي");
        // Verify Presentation Forms-B UTF-8 byte length is > 64 and <= 128!
        CHECK(longArabicSpk.size() > 64u && longArabicSpk.size() <= 128u);
        pack.addSpeakerName("Jason", "جيسون", av::shaper::ShapingMode::VisualRtl);
        pack.addSubtitle("Stay down!", "انبطح أرضًا!", av::shaper::ShapingMode::VisualRtl);
        // Add identical Arabic string as BOTH label and subtitle to verify arena string interning!
        pack.addLabel(0x44440001u, "انبطح أرضًا!", av::shaper::ShapingMode::VisualRtl);
        pack.addLabel(0x44440002u, "انبطح أرضًا!", av::shaper::ShapingMode::VisualRtl);
        pack.finalize();

        // Arena interning: 2 labels + 1 subtitle sharing the exact same shaped text point to the exact same bytes!
        const char* l1 = pack.findLabelText(0x44440001u);
        const char* l2 = pack.findLabelText(0x44440002u);
        const char* s1 = pack.findSubtitleExact("Stay down!");
        CHECK(l1 != nullptr && l1 == l2 && l1 == s1);

        // Long Arabic speaker name (> 64 bytes, <= 128 bytes) + long color tag (> 32, <= 48 bytes) + uppercase :~S~!
        char out[512]{};
        const std::string longTag = "~HUD_COLOUR_NET_PLAYER10_DARK_ALT~";  // 34 bytes (closeTag = 33 > 32, <= 48)
        CHECK(longTag.size() > 33u && longTag.size() <= 49u);
        const std::string rawLong = longTag + longArabicSpk + ":~S~ Stay down!";
        CHECK(pack.formatSubtitleMatch(rawLong, out, sizeof(out)));
        CHECK(std::string(out) ==
              (av::shaper::shapeVisualRtlUtf8("انبطح أرضًا!") + " " + longTag + ":" + longArabicSpk + "~s~"));

        // Uppercase :~S~ with normal speaker name translated via speaker table
        CHECK(pack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~S~ Stay down!", out, sizeof(out)));
        CHECK(std::string(out) ==
              (av::shaper::shapeVisualRtlUtf8("انبطح أرضًا!") + " ~HC_0xFFAA00~:" + av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~"));

        // Over-limit speaker (> 128 bytes) rejected cleanly
        const std::string tooLongSpk(129u, 'A');
        CHECK(!pack.formatSubtitleMatch("~r~" + tooLongSpk + ":~s~ Stay down!", out, sizeof(out)));
    }

    // 17d. FullGameTableDumper Unloaded Allocated Slots + hashNodes (+0x80/+0x88) + Continuous Delta + Restart Preload
    {
        full_dump_mock::g_st = full_dump_mock::MockStreamState{};
        full_dump_mock::g_st.poolCap = 6u;

        dump_mock::MockTextEntry eMap0{dump_mock::kMockTextEntryVtbl, "Map Resident 0"};
        dump_mock::MockTextEntry eUnl1{dump_mock::kMockTextEntryVtbl, "Unloaded Alloc Slot 1"};
        dump_mock::MockTextEntry eHash2{dump_mock::kMockTextEntryVtbl, "HashNode Unloaded Slot 2"};
        dump_mock::MockTextEntry eDelta4{dump_mock::kMockTextEntryVtbl, "Delta Unloaded Slot 4"};
        dump_mock::MockTextEntry eDelta5{dump_mock::kMockTextEntryVtbl, "Delta Map Slot 5"};

        auto makeSingleGroup = [](uint32_t h, dump_mock::MockTextEntry* e) {
            dump_mock::MockSwissGroup g{};
            std::memset(g.ctrl, 0x80, sizeof(g.ctrl));
            g.ctrl[0] = static_cast<uint8_t>(h & 0x7Fu);
            g.entries[0] = {h, 0u, e};
            return g;
        };
        dump_mock::MockSwissGroup g0 = makeSingleGroup(0x31000000u, &eMap0);
        dump_mock::MockSwissGroup g1 = makeSingleGroup(0x31000001u, &eUnl1);
        dump_mock::MockSwissGroup g2 = makeSingleGroup(0x31000002u, &eHash2);
        dump_mock::MockSwissGroup g4 = makeSingleGroup(0x31000004u, &eDelta4);
        dump_mock::MockSwissGroup g5 = makeSingleGroup(0x31000005u, &eDelta5);

        dump_mock::MockTextMap m0{1u, 0u, &g0};
        dump_mock::MockTextMap m1{1u, 0u, &g1};
        dump_mock::MockTextMap m2{1u, 0u, &g2};
        dump_mock::MockTextMap m4{1u, 0u, &g4};
        dump_mock::MockTextMap m5{1u, 0u, &g5};

        full_dump_mock::g_st.maps[0] = &m0;
        full_dump_mock::g_st.maps[1] = &m1;
        full_dump_mock::g_st.maps[2] = &m2;
        full_dump_mock::g_st.maps[4] = &m4;
        full_dump_mock::g_st.maps[5] = &m5;
        full_dump_mock::g_st.loaded[0] = true;   // Resident
        full_dump_mock::g_st.loaded[1] = false;  // Unloaded allocated slot -> MUST be streamed!
        full_dump_mock::g_st.loaded[2] = false;  // Unloaded hashNode-only slot -> MUST be streamed!
        full_dump_mock::g_st.loaded[4] = false;  // Mounted later in Delta Pass #1!
        full_dump_mock::g_st.loaded[5] = false;  // Mounted later in Delta Pass #1!

        struct MockHashNode {
            uint32_t assetHash;
            uint32_t slotIdx;
            int32_t  nextIdx;
        };
        static_assert(sizeof(MockHashNode) == 12);
        MockHashNode hashNodes[4]{};
        // High bits set in slotIdx (0x80400002) -> MUST mask & 0x3FFFFF to get allocated slotIdx 2!
        hashNodes[0] = {0xEE000002u, 0x80400002u, -1};
        hashNodes[1] = {0xEE000001u, 0x00000001u, -1};  // Duplicate of allocated slot 1 -> MUST NOT double-queue!
        hashNodes[2] = {0xDEADBEEFu, 0x00000003u, -1};  // Unallocated slot 3 (bit 3 == 0) -> P1 guard MUST NEVER request!

        dump_mock::MockDef def0{&m0};
        dump_mock::MockPoolSlot pool[6]{};
        pool[0] = {&def0,    0xBB000000u, 0u, {}};  // Resident (already in g_TableNameMap with tableHash != assetHash!)
        pool[1] = {nullptr,  0xEE000001u, 0u, {}};  // UNLOADED allocated slot (pDef == nullptr, valid fileNameHash!)
        pool[2] = {nullptr,  0x00000000u, 0u, {}};  // UNLOADED allocated slot whose hash comes from hashNodes[0]!
        pool[4] = {nullptr,  0xEE000004u, 0u, {}};  // Will be allocated on Delta Pass #1

        // Bits 0, 1, 2 allocated; bit 3 intentionally UNALLOCATED (0) to verify P1 stale hashNode guard!
        uint8_t allocBits[2] = {static_cast<uint8_t>((1u << 0) | (1u << 1) | (1u << 2)), 0u};
        alignas(16) uint8_t storeMem[0xA8]{};
        static const uint64_t kFullStoreVt = 0xCAFE0510CAFE0510ull;
        *reinterpret_cast<const void**>(storeMem + 0x00)    = &kFullStoreVt;
        *reinterpret_cast<uint32_t*>(storeMem + 0x08)       = full_dump_mock::g_st.baseIndex;
        *reinterpret_cast<const void**>(storeMem + 0x38)    = pool;
        *reinterpret_cast<uint32_t*>(storeMem + 0x40)       = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
        *reinterpret_cast<uint32_t*>(storeMem + 0x44)       = 6u;
        *reinterpret_cast<uint32_t*>(storeMem + 0x48)       = 3u;  // allocatedCount
        *reinterpret_cast<const uint8_t**>(storeMem + 0x60) = allocBits;
        *reinterpret_cast<const void**>(storeMem + 0x80)    = hashNodes;
        *reinterpret_cast<uint32_t*>(storeMem + 0x88)       = 3u;  // hashNodeCount (array scan cap)
        *reinterpret_cast<uint32_t*>(storeMem + 0xA0)       = 2u;  // liveHashCount (+0xA0)

        uint32_t mountedPacks = 1u;
        uint32_t tableMapCnt  = 1u;

        full_dump_mock::MockTableNameGroup tgrp{};
        std::memset(tgrp.ctrl, 0x80, sizeof(tgrp.ctrl));
        tgrp.ctrl[0] = static_cast<uint8_t>(0xBB000000u & 0x7Fu);
        tgrp.slots[0] = {0xBB000000u, 0xAA000000u, 0u};
        uint32_t numMapGroups = 1u;
        const uint8_t* mapGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrp);

        av::dumper::StreamingRuntimeFns srt{};
        srt.storeBaseIndexPtr              = &full_dump_mock::g_st.baseIndex;
        srt.storePoolCapPtr                = &full_dump_mock::g_st.poolCap;
        srt.tableMapNumGroupsPtr           = &numMapGroups;
        srt.tableMapGroupsPtr              = &mapGroupsPtr;
        srt.textMetaDataStorePtr           = storeMem;
        srt.textMetaDataStoreVtable        = &kFullStoreVt;
        srt.textMetaDataStoreHasHashes     = true;
        srt.textMetaDataStoreHasLiveHashes = true;
        srt.mountedPacksCountPtr           = &mountedPacks;
        srt.tableMapCountPtr               = &tableMapCnt;
        srt.resolveStrIndex                = &full_dump_mock::mResolve;
        srt.request                        = &full_dump_mock::mRequest;
        srt.hasLoaded                      = &full_dump_mock::mHasLoaded;
        srt.release                        = &full_dump_mock::mRelease;
        srt.getSlotObject                  = &full_dump_mock::mGetSlotObject;

        const std::wstring outPath = avTestTempPath(L"av_test_v051_delta_dump.tsv");
        DeleteFileW(outPath.c_str());

        av::dumper::FullGameTableDumper dumper;
        CHECK(dumper.init(srt, outPath, nullptr, 0ull, 0ull, 2u));

        uint64_t fakeClock = GetTickCount64();
        for (int step = 0; step < 200 && !dumper.isFinished(); ++step) {
            dumper.tick(fakeClock);
            fakeClock += 25ull;
        }
        CHECK(dumper.isFinished());
        CHECK(dumper.stats().ok);
        CHECK(dumper.stats().tablesDumped == 3u);        // Slot 0 (map) + Slot 1 (unloaded alloc) + Slot 2 (allocated hashNode)!
        CHECK(dumper.stats().unloadedSlotsQueued == 2u); // Slots 1 & 2 streamed directly via baseIndex + slotIdx!
        CHECK(dumper.stats().hashNodeTablesAdded == 1u); // Slot 2 resolved from hashNodes; slot 1 deduped, slot 3 skipped!
        CHECK(dumper.stats().allocatedCount == 3u);
        CHECK(dumper.stats().hashNodeCount == 3u);
        CHECK(dumper.stats().liveHashCount == 2u);
        CHECK(dumper.stats().mountedPacksCount == 1u);
        CHECK(dumper.stats().tableNameMapCount == 1u);
        CHECK(full_dump_mock::g_st.activeReqs == 0);
        CHECK(full_dump_mock::g_st.reqCount == 2u && full_dump_mock::g_st.relCount == 2u);
        // P1 Negative check: unallocated hashNode slot 3 MUST NEVER be passed to strRequest::Request!
        CHECK(full_dump_mock::g_st.reqAttempts[3] == 0u);

        // No growth yet -> ticking in State::Done MUST be a no-op (0 new passes, 0 new requests)!
        fakeClock += 5000ull;
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::Done);
        CHECK(dumper.stats().deltaPasses == 0u);
        CHECK(full_dump_mock::g_st.reqCount == 2u);

        // Now simulate a new mission/DLC pack mount: allocate unloaded slot 4 + add slot 5 to g_TableNameMap!
        allocBits[0] |= static_cast<uint8_t>(1u << 4);
        *reinterpret_cast<uint32_t*>(storeMem + 0x48) = 4u;  // allocatedCount grew 3 -> 4
        *reinterpret_cast<uint32_t*>(storeMem + 0xA0) = 3u;  // liveHashCount grew 2 -> 3
        mountedPacks = 2u;
        tableMapCnt  = 2u;
        tgrp.ctrl[1] = static_cast<uint8_t>(0xBB000005u & 0x7Fu);
        tgrp.slots[1] = {0xBB000005u, 0xAA000005u, 0u};

        fakeClock += 5000ull;
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        for (int step = 0; step < 200 && !dumper.isFinished(); ++step) {
            fakeClock += 25ull;
            dumper.tick(fakeClock);
        }
        CHECK(dumper.isFinished() && dumper.stats().ok);
        CHECK(dumper.stats().deltaPasses == 1u);
        CHECK(dumper.stats().tablesDumped == 5u);
        CHECK(dumper.stats().uniqueHashes == 5u);
        CHECK(full_dump_mock::g_st.activeReqs == 0);
        CHECK(full_dump_mock::g_st.reqAttempts[3] == 0u);

        {
            std::ifstream in(outPath, std::ios::binary);
            std::ostringstream ss;
            ss << in.rdbuf();
            const std::string tsv = ss.str();
            CHECK(tsv.find("0xBB000000\t0xAA000000\t0x31000000\tMap Resident 0\n") != std::string::npos);
            CHECK(tsv.find("0xEE000001\t0xEE000001\t0x31000001\tUnloaded Alloc Slot 1\n") != std::string::npos);
            CHECK(tsv.find("0xEE000002\t0xEE000002\t0x31000002\tHashNode Unloaded Slot 2\n") != std::string::npos);
            CHECK(tsv.find("0xEE000004\t0xEE000004\t0x31000004\tDelta Unloaded Slot 4\n") != std::string::npos);
            CHECK(tsv.find("0xBB000005\t0xAA000005\t0x31000005\tDelta Map Slot 5\n") != std::string::npos);
            // Zero duplicate Pass-1 rows after delta append!
            const size_t first0 = tsv.find("0x31000000\tMap Resident 0");
            CHECK(first0 != std::string::npos && tsv.find("0x31000000\tMap Resident 0", first0 + 1) == std::string::npos);
        }

        // Restart accumulation test (P2 dedup fix: tableNameHash != assetHash for slot 0 MUST NOT re-dump!):
        const uint32_t reqsBeforeRestart = full_dump_mock::g_st.reqCount;
        av::dumper::FullGameTableDumper restartDumper;
        CHECK(restartDumper.init(srt, outPath, nullptr, 0ull, 0ull, 2u));
        fakeClock += 25ull;
        restartDumper.tick(fakeClock);
        CHECK(restartDumper.isFinished() && restartDumper.stats().ok);
        CHECK(restartDumper.stats().preloadedRows == 5u);
        CHECK(restartDumper.stats().tablesDumped == 0u);  // Zero re-dumps including resident slot 0 (0xBB000000 != 0xAA000000)!
        CHECK(restartDumper.stats().uniqueHashes == 5u);
        CHECK(full_dump_mock::g_st.reqCount == reqsBeforeRestart);  // Zero redundant streaming on restart!

        CHECK(DeleteFileW(outPath.c_str()) != FALSE);
    }

    // 17e. P1 Negative Guards (Freed & Recycled Slot Before strRequest::Request) + P2 Unmount -> Smaller Remount Delta
    {
        // Part 1: Freed & recycled slots between queueing and wave execution MUST NEVER reach strRequest::Request!
        full_dump_mock::g_st = full_dump_mock::MockStreamState{};
        full_dump_mock::g_st.poolCap = 6u;

        dump_mock::MockTextEntry eRes{dump_mock::kMockTextEntryVtbl, "Resident Filler"};
        dump_mock::MockSwissGroup gRes{};
        std::memset(gRes.ctrl, 0x80, sizeof(gRes.ctrl));
        gRes.ctrl[0] = static_cast<uint8_t>(0x41000000u & 0x7Fu);
        gRes.entries[0] = {0x41000000u, 0u, &eRes};
        dump_mock::MockTextMap mRes{1u, 0u, &gRes};
        dump_mock::MockDef defRes{&mRes};

        // 4 resident slots (0..3) hit kMaxResidentPerTick=4 on Tick 1, leaving unloaded slots 4 & 5 queued for Tick 2!
        dump_mock::MockPoolSlot pool[6]{};
        for (uint32_t i = 0u; i < 4u; ++i) {
            pool[i] = {&defRes, 0xF0000000u + i, 0u, {}};
            full_dump_mock::g_st.maps[i] = &mRes;
            full_dump_mock::g_st.loaded[i] = true;
        }
        pool[4] = {nullptr, 0xF0000004u, 0u, {}};  // Will be FREED before Tick 2!
        pool[5] = {nullptr, 0xF0000005u, 0u, {}};  // Will be RECYCLED to a different hash before Tick 2!
        uint8_t allocBits[2] = {0x3Fu, 0u};        // Bits 0..5 all allocated on Tick 1

        alignas(16) uint8_t storeMem[0xA8]{};
        static const uint64_t kGuardVt = 0xCAFE0511CAFE0511ull;
        *reinterpret_cast<const void**>(storeMem + 0x00)    = &kGuardVt;
        *reinterpret_cast<uint32_t*>(storeMem + 0x08)       = full_dump_mock::g_st.baseIndex;
        *reinterpret_cast<const void**>(storeMem + 0x38)    = pool;
        *reinterpret_cast<uint32_t*>(storeMem + 0x40)       = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
        *reinterpret_cast<uint32_t*>(storeMem + 0x44)       = 6u;
        *reinterpret_cast<uint32_t*>(storeMem + 0x48)       = 6u;
        *reinterpret_cast<const uint8_t**>(storeMem + 0x60) = allocBits;

        full_dump_mock::MockTableNameGroup tgrpEmpty{};
        std::memset(tgrpEmpty.ctrl, 0x80, sizeof(tgrpEmpty.ctrl));
        uint32_t numMapGroups = 1u;
        const uint8_t* mapGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrpEmpty);

        av::dumper::StreamingRuntimeFns srt{};
        srt.storeBaseIndexPtr       = &full_dump_mock::g_st.baseIndex;
        srt.storePoolCapPtr         = &full_dump_mock::g_st.poolCap;
        srt.tableMapNumGroupsPtr    = &numMapGroups;
        srt.tableMapGroupsPtr       = &mapGroupsPtr;
        srt.textMetaDataStorePtr    = storeMem;
        srt.textMetaDataStoreVtable = &kGuardVt;
        srt.resolveStrIndex         = &full_dump_mock::mResolve;
        srt.request                 = &full_dump_mock::mRequest;
        srt.hasLoaded               = &full_dump_mock::mHasLoaded;
        srt.release                 = &full_dump_mock::mRelease;
        srt.getSlotObject           = &full_dump_mock::mGetSlotObject;

        const std::wstring guardOut = avTestTempPath(L"av_test_v051_slot_guard.tsv");
        DeleteFileW(guardOut.c_str());

        av::dumper::FullGameTableDumper guardDumper;
        CHECK(guardDumper.init(srt, guardOut, nullptr, 0ull, 0ull, 2u));

        uint64_t fakeClock = GetTickCount64();
        // Tick 1: queues all 6 slots, dumps 4 resident slots (hits kMaxResidentPerTick=4), stops before slots 4 & 5!
        guardDumper.tick(fakeClock);
        CHECK(!guardDumper.isFinished());
        CHECK(guardDumper.stats().tablesDumped == 4u);
        CHECK(full_dump_mock::g_st.reqCount == 0u);

        // Mutate pool BEFORE Tick 2: FREE slot 4 (clear bit 4) AND RECYCLE slot 5 (change fileNameHash)!
        allocBits[0] &= static_cast<uint8_t>(~(1u << 4));
        pool[5].fileNameHash = 0x99999995u;

        for (int step = 0; step < 32 && !guardDumper.isFinished(); ++step) {
            fakeClock += 25ull;
            guardDumper.tick(fakeClock);
        }
        CHECK(guardDumper.isFinished() && guardDumper.stats().ok);
        CHECK(guardDumper.stats().tablesDumped == 4u);
        CHECK(guardDumper.stats().tablesSkipped == 2u);      // Freed slot 4 + recycled slot 5 skipped cleanly!
        CHECK(full_dump_mock::g_st.reqCount == 0u);          // NEVER passed freed or recycled slot to strRequest::Request!
        CHECK(full_dump_mock::g_st.reqAttempts[4] == 0u);
        CHECK(full_dump_mock::g_st.reqAttempts[5] == 0u);
        CHECK(DeleteFileW(guardOut.c_str()) != FALSE);

        // Part 2 (P2): Mount Pack A (2 tables) -> Unmount Pack A -> Mount Pack B (1 table, SMALLER than Pack A!)
        // MUST lower baseline on unmount and trigger Delta Pass for Pack B despite count < Pack A peak!
        full_dump_mock::g_st = full_dump_mock::MockStreamState{};
        full_dump_mock::g_st.poolCap = 6u;

        dump_mock::MockTextEntry eBase0{dump_mock::kMockTextEntryVtbl, "Base Pack 0"};
        dump_mock::MockTextEntry ePackA1{dump_mock::kMockTextEntryVtbl, "Pack A Table 1"};
        dump_mock::MockTextEntry ePackA2{dump_mock::kMockTextEntryVtbl, "Pack A Table 2"};
        dump_mock::MockTextEntry ePackB4{dump_mock::kMockTextEntryVtbl, "Pack B Smaller Remount"};

        auto mkGrp = [](uint32_t h, dump_mock::MockTextEntry* e) {
            dump_mock::MockSwissGroup g{};
            std::memset(g.ctrl, 0x80, sizeof(g.ctrl));
            g.ctrl[0] = static_cast<uint8_t>(h & 0x7Fu);
            g.entries[0] = {h, 0u, e};
            return g;
        };
        dump_mock::MockSwissGroup gb0 = mkGrp(0x51000000u, &eBase0);
        dump_mock::MockSwissGroup ga1 = mkGrp(0x51000001u, &ePackA1);
        dump_mock::MockSwissGroup ga2 = mkGrp(0x51000002u, &ePackA2);
        dump_mock::MockSwissGroup gb4 = mkGrp(0x51000004u, &ePackB4);

        dump_mock::MockTextMap mb0{1u, 0u, &gb0};
        dump_mock::MockTextMap ma1{1u, 0u, &ga1};
        dump_mock::MockTextMap ma2{1u, 0u, &ga2};
        dump_mock::MockTextMap mb4{1u, 0u, &gb4};
        dump_mock::MockDef db0{&mb0};

        full_dump_mock::g_st.maps[0] = &mb0; full_dump_mock::g_st.loaded[0] = true;
        full_dump_mock::g_st.maps[1] = &ma1; full_dump_mock::g_st.loaded[1] = false;
        full_dump_mock::g_st.maps[2] = &ma2; full_dump_mock::g_st.loaded[2] = false;
        full_dump_mock::g_st.maps[4] = &mb4; full_dump_mock::g_st.loaded[4] = false;

        dump_mock::MockPoolSlot p2[6]{};
        p2[0] = {&db0,    0xA0000000u, 0u, {}};
        p2[1] = {nullptr, 0xA0000001u, 0u, {}};
        p2[2] = {nullptr, 0xA0000002u, 0u, {}};
        p2[4] = {nullptr, 0xB0000004u, 0u, {}};
        uint8_t bits2[2] = {0x01u, 0u};  // Pass 1: only base slot 0

        alignas(16) uint8_t store2[0xA8]{};
        *reinterpret_cast<const void**>(store2 + 0x00)    = &kGuardVt;
        *reinterpret_cast<uint32_t*>(store2 + 0x08)       = full_dump_mock::g_st.baseIndex;
        *reinterpret_cast<const void**>(store2 + 0x38)    = p2;
        *reinterpret_cast<uint32_t*>(store2 + 0x40)       = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
        *reinterpret_cast<uint32_t*>(store2 + 0x44)       = 6u;
        *reinterpret_cast<uint32_t*>(store2 + 0x48)       = 1u;  // allocatedCount = 1
        *reinterpret_cast<const uint8_t**>(store2 + 0x60) = bits2;
        *reinterpret_cast<uint32_t*>(store2 + 0xA0)       = 1u;  // liveHashCount = 1

        uint32_t mounted2 = 1u;
        uint32_t mapCnt2  = 0u;
        av::dumper::StreamingRuntimeFns srt2 = srt;
        srt2.textMetaDataStorePtr           = store2;
        srt2.textMetaDataStoreHasHashes     = true;
        srt2.textMetaDataStoreHasLiveHashes = true;
        srt2.mountedPacksCountPtr           = &mounted2;
        srt2.tableMapCountPtr               = &mapCnt2;

        const std::wstring unmountOut = avTestTempPath(L"av_test_v051_unmount_remount.tsv");
        DeleteFileW(unmountOut.c_str());

        av::dumper::FullGameTableDumper uDumper;
        CHECK(uDumper.init(srt2, unmountOut, nullptr, 0ull, 0ull, 2u));
        for (int step = 0; step < 32 && !uDumper.isFinished(); ++step) {
            fakeClock += 25ull;
            uDumper.tick(fakeClock);
        }
        CHECK(uDumper.isFinished() && uDumper.stats().ok && uDumper.stats().tablesDumped == 1u);

        // 1. Mount Pack A (2 tables: slots 1 & 2 -> peak allocatedCount=3, liveHashCount=3, mountedPacks=2)
        bits2[0] = static_cast<uint8_t>((1u << 0) | (1u << 1) | (1u << 2));
        *reinterpret_cast<uint32_t*>(store2 + 0x48) = 3u;
        *reinterpret_cast<uint32_t*>(store2 + 0xA0) = 3u;
        mounted2 = 2u;
        fakeClock += 5000ull;
        uDumper.tick(fakeClock);
        CHECK(uDumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        for (int step = 0; step < 200 && !uDumper.isFinished(); ++step) {
            fakeClock += 25ull;
            uDumper.tick(fakeClock);
        }
        CHECK(uDumper.isFinished() && uDumper.stats().deltaPasses == 1u && uDumper.stats().tablesDumped == 3u);

        // 2. Unmount Pack A (allocatedCount 3->1, liveHashCount 3->1, mountedPacks 2->1) -> MUST lower baseline, 0 delta pass!
        bits2[0] = 0x01u;
        *reinterpret_cast<uint32_t*>(store2 + 0x48) = 1u;
        *reinterpret_cast<uint32_t*>(store2 + 0xA0) = 1u;
        mounted2 = 1u;
        const uint32_t reqsBeforeUnmount = full_dump_mock::g_st.reqCount;
        fakeClock += 5000ull;
        uDumper.tick(fakeClock);
        CHECK(uDumper.state() == av::dumper::FullGameTableDumper::State::Done);
        CHECK(uDumper.stats().deltaPasses == 1u);
        CHECK(uDumper.stats().allocatedCount == 1u && uDumper.stats().liveHashCount == 1u);
        CHECK(full_dump_mock::g_st.reqCount == reqsBeforeUnmount);

        // 3. Mount Pack B (1 table: slot 4 -> allocatedCount=2 < Pack A peak 3, liveHashCount=2 < 3!)
        //    MUST trigger Delta Pass #2 and dump Pack B cleanly!
        bits2[0] = static_cast<uint8_t>((1u << 0) | (1u << 4));
        *reinterpret_cast<uint32_t*>(store2 + 0x48) = 2u;
        *reinterpret_cast<uint32_t*>(store2 + 0xA0) = 2u;
        mounted2 = 2u;
        fakeClock += 5000ull;
        uDumper.tick(fakeClock);
        CHECK(uDumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        for (int step = 0; step < 200 && !uDumper.isFinished(); ++step) {
            fakeClock += 25ull;
            uDumper.tick(fakeClock);
        }
        CHECK(uDumper.isFinished() && uDumper.stats().ok);
        CHECK(uDumper.stats().deltaPasses == 2u);
        CHECK(uDumper.stats().tablesDumped == 4u);
        CHECK(full_dump_mock::g_st.activeReqs == 0);
        {
            std::ifstream in(unmountOut, std::ios::binary);
            std::ostringstream ss;
            ss << in.rdbuf();
            const std::string tsv = ss.str();
            CHECK(tsv.find("0xA0000000\t0xA0000000\t0x51000000\tBase Pack 0\n") != std::string::npos);
            CHECK(tsv.find("0xA0000001\t0xA0000001\t0x51000001\tPack A Table 1\n") != std::string::npos);
            CHECK(tsv.find("0xA0000002\t0xA0000002\t0x51000002\tPack A Table 2\n") != std::string::npos);
            CHECK(tsv.find("0xB0000004\t0xB0000004\t0x51000004\tPack B Smaller Remount\n") != std::string::npos);
        }
        CHECK(DeleteFileW(unmountOut.c_str()) != FALSE);
    }
}

// ---- 18. v0.5.2 Story-Cutscene & Shaper Root-Cause Fixes --------------------------------------
void testV052StoryCutsceneAndShaperFixes() {
    // 18a. [P1] FullGameTableDumper mid-wave pack mount (story000 mounts while StreamingWave is in flight)
    //      MUST preserve scannedDiag_ at finishAndCommit() and trigger immediate follow-up delta pass!
    {
        full_dump_mock::g_st = full_dump_mock::MockStreamState{};
        full_dump_mock::g_st.poolCap = 6u;

        dump_mock::MockTextEntry eBase0{dump_mock::kMockTextEntryVtbl, "Base Resident 0"};
        dump_mock::MockTextEntry eWave1{dump_mock::kMockTextEntryVtbl, "Initial Unloaded 1"};
        dump_mock::MockTextEntry eStory4{dump_mock::kMockTextEntryVtbl, "Story000 MidWave Meta 4"};
        dump_mock::MockTextEntry eStory5{dump_mock::kMockTextEntryVtbl, "Story000 MidWave Map 5"};

        auto mkGrp = [](uint32_t h, dump_mock::MockTextEntry* e) {
            dump_mock::MockSwissGroup g{};
            std::memset(g.ctrl, 0x80, sizeof(g.ctrl));
            g.ctrl[0] = static_cast<uint8_t>(h & 0x7Fu);
            g.entries[0] = {h, 0u, e};
            return g;
        };
        dump_mock::MockSwissGroup g0 = mkGrp(0x61000000u, &eBase0);
        dump_mock::MockSwissGroup g1 = mkGrp(0x61000001u, &eWave1);
        dump_mock::MockSwissGroup g4 = mkGrp(0x61000004u, &eStory4);
        dump_mock::MockSwissGroup g5 = mkGrp(0x61000005u, &eStory5);

        dump_mock::MockTextMap m0{1u, 0u, &g0};
        dump_mock::MockTextMap m1{1u, 0u, &g1};
        dump_mock::MockTextMap m4{1u, 0u, &g4};
        dump_mock::MockTextMap m5{1u, 0u, &g5};
        dump_mock::MockDef d0{&m0};

        full_dump_mock::g_st.maps[0] = &m0; full_dump_mock::g_st.loaded[0] = true;
        full_dump_mock::g_st.maps[1] = &m1; full_dump_mock::g_st.loaded[1] = false;
        full_dump_mock::g_st.maps[4] = &m4; full_dump_mock::g_st.loaded[4] = false;
        full_dump_mock::g_st.maps[5] = &m5; full_dump_mock::g_st.loaded[5] = false;

        dump_mock::MockPoolSlot pool[6]{};
        pool[0] = {&d0,     0x70000000u, 0u, {}};
        pool[1] = {nullptr, 0x70000001u, 0u, {}};
        pool[4] = {nullptr, 0x57087004u, 0u, {}};  // story000 metaStore slot mounted mid-wave!
        pool[5] = {nullptr, 0x57087005u, 0u, {}};  // story000 g_TableNameMap slot mounted mid-wave!
        uint8_t allocBits[2] = {static_cast<uint8_t>((1u << 0) | (1u << 1)), 0u};

        alignas(16) uint8_t storeMem[0xA8]{};
        static const uint64_t kV052Vt = 0xCAFE0520CAFE0520ull;
        *reinterpret_cast<const void**>(storeMem + 0x00)    = &kV052Vt;
        *reinterpret_cast<uint32_t*>(storeMem + 0x08)       = full_dump_mock::g_st.baseIndex;
        *reinterpret_cast<const void**>(storeMem + 0x38)    = pool;
        *reinterpret_cast<uint32_t*>(storeMem + 0x40)       = static_cast<uint32_t>(sizeof(dump_mock::MockPoolSlot));
        *reinterpret_cast<uint32_t*>(storeMem + 0x44)       = 6u;
        *reinterpret_cast<uint32_t*>(storeMem + 0x48)       = 2u;  // allocatedCount = 2 at scan time
        *reinterpret_cast<const uint8_t**>(storeMem + 0x60) = allocBits;
        *reinterpret_cast<uint32_t*>(storeMem + 0x88)       = 0u;
        *reinterpret_cast<uint32_t*>(storeMem + 0xA0)       = 2u;  // liveHashCount = 2 at scan time

        uint32_t mountedPacks = 1u;
        uint32_t tableMapCnt  = 1u;
        full_dump_mock::MockTableNameGroup tgrp{};
        std::memset(tgrp.ctrl, 0x80, sizeof(tgrp.ctrl));
        tgrp.ctrl[0]  = static_cast<uint8_t>(0xBB000000u & 0x7Fu);
        tgrp.slots[0] = {0xBB000000u, 0xAA000000u, 0u};  // Resident slot 0
        uint32_t numMapGroups = 1u;
        const uint8_t* mapGroupsPtr = reinterpret_cast<const uint8_t*>(&tgrp);

        av::dumper::StreamingRuntimeFns srt{};
        srt.storeBaseIndexPtr              = &full_dump_mock::g_st.baseIndex;
        srt.storePoolCapPtr                = &full_dump_mock::g_st.poolCap;
        srt.tableMapNumGroupsPtr           = &numMapGroups;
        srt.tableMapGroupsPtr              = &mapGroupsPtr;
        srt.textMetaDataStorePtr           = storeMem;
        srt.textMetaDataStoreVtable        = &kV052Vt;
        srt.textMetaDataStoreHasHashes     = true;
        srt.textMetaDataStoreHasLiveHashes = true;
        srt.mountedPacksCountPtr           = &mountedPacks;
        srt.tableMapCountPtr               = &tableMapCnt;
        srt.resolveStrIndex                = &full_dump_mock::mResolve;
        srt.request                        = &full_dump_mock::mRequest;
        srt.hasLoaded                      = &full_dump_mock::mHasLoaded;
        srt.release                        = &full_dump_mock::mRelease;
        srt.getSlotObject                  = &full_dump_mock::mGetSlotObject;

        const std::wstring outPath = avTestTempPath(L"av_test_v052_midwave_delta.tsv");
        DeleteFileW(outPath.c_str());

        av::dumper::FullGameTableDumper dumper;
        CHECK(dumper.init(srt, outPath, nullptr, 0ull, 0ull, 2u));

        uint64_t fakeClock = GetTickCount64();
        // Tick 1: scans g_TableNameMap (dumps resident slot 0), then enqueueExtraMetaStoreSlots() scans store
        // (latches metaStoreScanned_ = true and queues unloaded slot 1!).
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        // Tick 2: pollCurrentWave starts wave for slot 1 (strRequest::Request called; still pending!)
        fakeClock += 25ull;
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        CHECK(full_dump_mock::g_st.activeReqs == 1);

        // MID-WAVE PACK MOUNT (simulates story000 mounting AFTER scan while StreamingWave is still streaming slot 1!):
        allocBits[0] |= static_cast<uint8_t>((1u << 4) | (1u << 5));
        *reinterpret_cast<uint32_t*>(storeMem + 0x48) = 4u;  // allocatedCount 2 -> 4
        *reinterpret_cast<uint32_t*>(storeMem + 0xA0) = 4u;  // liveHashCount  2 -> 4
        mountedPacks = 2u;                                   // mountedPacks   1 -> 2
        tableMapCnt  = 2u;                                   // tableMapCount  1 -> 2
        tgrp.ctrl[1]  = static_cast<uint8_t>(0x57087005u & 0x7Fu);
        tgrp.slots[1] = {0x57087005u, 0xAA000005u, 0u};

        // Finish initial wave -> finishAndCommit() MUST commit scannedDiag_ (NOT post-wave counts!).
        for (int step = 0; step < 32 && !dumper.isFinished(); ++step) {
            fakeClock += 25ull;
            dumper.tick(fakeClock);
        }
        CHECK(dumper.isFinished() && dumper.stats().ok);
        CHECK(dumper.stats().tablesDumped == 2u);
        CHECK(dumper.stats().deltaPasses == 0u);
        CHECK(dumper.stats().allocatedCount == 2u);
        CHECK(dumper.stats().liveHashCount == 2u);
        CHECK(dumper.stats().mountedPacksCount == 1u);
        CHECK(dumper.stats().tableNameMapCount == 1u);

        // Very next delta check MUST immediately detect story000 (cur != last*) and stream BOTH new tables!
        fakeClock += 25ull;
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::StreamingWave);
        CHECK(dumper.stats().deltaPasses == 1u);

        for (int step = 0; step < 64 && !dumper.isFinished(); ++step) {
            fakeClock += 25ull;
            dumper.tick(fakeClock);
        }
        CHECK(dumper.isFinished() && dumper.stats().ok);
        CHECK(dumper.stats().deltaPasses == 1u);
        CHECK(dumper.stats().tablesDumped == 4u);
        CHECK(dumper.stats().uniqueHashes == 4u);
        CHECK(dumper.stats().allocatedCount == 4u);
        CHECK(dumper.stats().liveHashCount == 4u);
        CHECK(dumper.stats().mountedPacksCount == 2u);
        CHECK(dumper.stats().tableNameMapCount == 2u);
        CHECK(full_dump_mock::g_st.activeReqs == 0);

        // Steady-state tick after delta completion MUST NOT fire a redundant Delta Pass #2!
        fakeClock += 5000ull;
        dumper.tick(fakeClock);
        CHECK(dumper.state() == av::dumper::FullGameTableDumper::State::Done);
        CHECK(dumper.stats().deltaPasses == 1u);

        {
            std::ifstream in(outPath, std::ios::binary);
            std::ostringstream ss;
            ss << in.rdbuf();
            const std::string tsv = ss.str();
            CHECK(tsv.find("0xBB000000\t0xAA000000\t0x61000000\tBase Resident 0\n") != std::string::npos);
            CHECK(tsv.find("0x70000001\t0x70000001\t0x61000001\tInitial Unloaded 1\n") != std::string::npos);
            CHECK(tsv.find("0x57087004\t0x57087004\t0x61000004\tStory000 MidWave Meta 4\n") != std::string::npos);
            CHECK(tsv.find("0x57087005\t0xAA000005\t0x61000005\tStory000 MidWave Map 5\n") != std::string::npos);
        }
        CHECK(DeleteFileW(outPath.c_str()) != FALSE);
    }

    // 18b. [P1] ~lr:...~ Speech-Split Tag Support (VisualRtl, Logical, wrapRtlLogical, containsRageSpeechSplitTag)
    {
        const std::string c1 = "لا تتحرك من مكانك";
        const std::string c2 = "الشرطة تحاصر المبنى!";
        const std::string c3 = "لنخرج من الباب الخلفي.";
        const std::string s1 = av::shaper::shapeVisualRtlUtf8(c1);
        const std::string s2 = av::shaper::shapeVisualRtlUtf8(c2);
        const std::string s3 = av::shaper::shapeVisualRtlUtf8(c3);

        const std::string lrDialogue = "~lr:0:2.5~" + c1 + "~sl:0.15~" + c2 + "~LR:0.4:1.8~" + c3;
        const std::string visLr = av::shaper::shapeUtf8(lrDialogue, av::shaper::ShapingMode::VisualRtl);
        CHECK(visLr == ("~lr:0:2.5~" + s1 + "~sl:0.15~" + s2 + "~LR:0.4:1.8~" + s3));
        CHECK(visLr.rfind("~lr:0:2.5~", 0) == 0u);  // Zero text before leading ~lr:!

        const std::string logLr = av::shaper::shapeUtf8(lrDialogue, av::shaper::ShapingMode::Logical);
        CHECK(logLr == ("~lr:0:2.5~" + av::shaper::shapeLogicalUtf8(c1) +
                        "~sl:0.15~" + av::shaper::shapeLogicalUtf8(c2) +
                        "~LR:0.4:1.8~" + av::shaper::shapeLogicalUtf8(c3)));

        // Unclosed color inside ~lr: chunk MUST NOT bleed across next ~lr: / ~sl: / ~rp~ chunk!
        const std::string lrColor = "~lr:0:1.0~~r~" + c1 + "~lr:0.3~" + c2;
        CHECK(av::shaper::shapeVisualRtlUtf8(lrColor) == ("~lr:0:1.0~~r~" + s1 + "~lr:0.3~" + s2));

        // 1-char color tag ~l~ MUST remain a color tag (NOT a speech split tag!)
        const std::string blackTag = "نص ~l~أسود~s~ هنا";
        const std::string visBlack = av::shaper::shapeVisualRtlUtf8(blackTag);
        CHECK(visBlack.find("~l~" + av::shaper::shapeVisualRtlUtf8("أسود") + "~s~") != std::string::npos);

        // containsRageSpeechSplitTag exact classification
        CHECK(av::shaper::containsRageSpeechSplitTag("~lr:0:2.5~مرحبا"));
        CHECK(av::shaper::containsRageSpeechSplitTag("نص ~LR:0.1~ نص"));
        CHECK(av::shaper::containsRageSpeechSplitTag("~sl:0:1.0~مرحبا"));
        CHECK(av::shaper::containsRageSpeechSplitTag("أول~rp~ثاني"));
        CHECK(!av::shaper::containsRageSpeechSplitTag("~l~لون أسود~s~"));
        CHECK(!av::shaper::containsRageSpeechSplitTag("~lr_not_split~ نص"));
        CHECK(!av::shaper::containsRageSpeechSplitTag("~rptinshpshftr~ نص"));
        CHECK(!av::shaper::containsRageSpeechSplitTag("~t~نص مترجم"));

        // wrapRtlLogical wraps each ~lr:...~ chunk independently without crossing boundaries!
        const std::string long1 = "السطر الأول من الحوار الطويل يظهر في الأعلى والسطر الثاني يظهر في الأسفل";
        const std::string long2 = "وهذه الجملة الثانية تبدأ بعد وسم الانقسام وتلتف لوحدها بشكل سليم تمامًا";
        const std::string wrappedLr = av::shaper::wrapRtlLogical(
            "~lr:0:4.0~" + long1 + "~lr:0.25~" + long2, 36u);
        CHECK(wrappedLr.rfind("~lr:0:4.0~", 0) == 0u);
        const size_t lr2Pos = wrappedLr.find("~lr:0.25~");
        CHECK(lr2Pos != std::string::npos && lr2Pos > 10u);
        CHECK(wrappedLr.substr(10u, lr2Pos - 10u).find("~n~") != std::string::npos);
        CHECK(wrappedLr.substr(lr2Pos + 9u).find("~n~") != std::string::npos);
        const std::string visWrappedLr = av::shaper::shapeVisualRtlUtf8(wrappedLr);
        CHECK(visWrappedLr.rfind("~lr:0:4.0~", 0) == 0u);
        const size_t visLr2 = visWrappedLr.find("~lr:0.25~");
        CHECK(visLr2 != std::string::npos);
        CHECK(visWrappedLr.find(av::shaper::shapeVisualRtlUtf8("الأول")) < visLr2);
        CHECK(visWrappedLr.find(av::shaper::shapeVisualRtlUtf8("الثانية")) > visLr2);
    }

    // 18c. [P1] General Non-Hardcoded Dialogue Table Wrapping (50 cols) vs UI Exclusion (0 cols)
    {
        const std::string longDialogue =
            "اسمعني كويس يا جيسون، لازم نتحرك دحين قبل ما تقفل الشرطة كل مخارج مدينة فايس سيتي.";
        const std::string shortMenu = "إعدادات الصوت";
        CHECK(av::shaper::maxVisualLineWidth(longDialogue) > 50u);
        CHECK(av::shaper::maxVisualLineWidth(shortMenu) <= 20u);

        // Non-hardcoded story000 & ambient tables infer 50 cols for long dialogue & dialogue-like tables!
        CHECK(av::shaper::inferWrapColsForTable(0x57087000u, longDialogue, false) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0x57087000u, shortMenu, true) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0x57087000u, shortMenu, false) == 0u);  // Short non-dialogue untouched!
        CHECK(av::shaper::inferWrapColsForTable(0x91234567u, "~lr:0:2.0~قصير", false) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0u, "~sl:0:2.0~" + longDialogue, false) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0u, "~lr:0:2.0~" + longDialogue, false) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0u, "أول~rp~ثاني", false) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0u, shortMenu, false) == 0u);

        // Known UI / item / vehicle / cosmetic tables MUST stay excluded (0 cols, except WhatUp=32 & global=40/0)!
        const uint32_t excludedUiTables[13] = {
            0x990CAFBCu, 0x8868DE77u, 0xA6D93246u, 0xFA0954F4u, 0xDE34EE24u,
            0x59CA1380u, 0x85B6FB16u, 0xE8232C08u, 0x19992A8Bu, 0xB0382EFCu,
            0x12721E70u, 0xB5C5CBEAu, 0xA4FEB6F7u,
        };
        for (uint32_t uiHash : excludedUiTables) {
            CHECK(av::shaper::isExcludedNonDialogueTable(uiHash));
            CHECK(av::shaper::inferWrapColsForTable(uiHash, longDialogue, false) == 0u);
        }
        CHECK(av::shaper::isExcludedNonDialogueTable(0xDB982272u));
        CHECK(av::shaper::isExcludedNonDialogueTable(0xB72C255Cu));
        CHECK(av::shaper::inferWrapColsForTable(0xB72C255Cu, longDialogue) == 32u);
        CHECK(av::shaper::inferWrapColsForTable(0xDB982272u, shortMenu) == 0u);
        CHECK(av::shaper::inferWrapColsForTable(0xDB982272u, "اضغط ~INPUT_CONTEXT~ للتفاعل") == 40u);
        CHECK(av::shaper::inferWrapColsForTable(0x257E5BACu, shortMenu) == 50u);
        CHECK(av::shaper::inferWrapColsForTable(0x63D0BDFEu, shortMenu) == 50u);

        // End-to-end avpack_builder.exe --wrap-by-table CLI verification for story000 + UI exclusion + ~lr:
        wchar_t exePath[MAX_PATH]{};
        const DWORD exeLen = GetModuleFileNameW(nullptr, exePath, MAX_PATH);
        if (exeLen > 0 && exeLen < MAX_PATH) {
            std::wstring dir(exePath, exeLen);
            const size_t slash = dir.find_last_of(L"\\/");
            dir = (slash == std::wstring::npos) ? L".\\" : dir.substr(0, slash + 1);
            const std::wstring builderExe = dir + L"avpack_builder.exe";
            if (GetFileAttributesW(builderExe.c_str()) != INVALID_FILE_ATTRIBUTES) {
                const std::wstring tmpLbl = dir + L"_avpack_v052_lbl.tsv";
                const std::wstring tmpOut = dir + L"_avpack_v052_out.bin";
                DeleteFileW(tmpLbl.c_str());
                DeleteFileW(tmpOut.c_str());
                {
                    std::ofstream lf(tmpLbl, std::ios::binary | std::ios::trunc);
                    // Newly dumped story000 table (0x57087000, NOT hardcoded!): long line wraps, short line stays intact!
                    lf << "0x71000001\t" << longDialogue << "\t0x57087000\n";
                    lf << "0x71000002\tتمام يا صاحبي.\t0x57087000\n";
                    // Excluded UI tables (0xA4FEB6F7 settings & 0x85B6FB16 vehicles): long text MUST NOT wrap!
                    lf << "0x71000003\t" << longDialogue << "\t0xA4FEB6F7\n";
                    lf << "0x71000004\t" << longDialogue << "\t0x85B6FB16\n";
                    // Untagged 2-col entry with ~lr: speech tag: MUST wrap at 50 cols & keep leading ~lr: at index 0!
                    lf << "0x71000005\t~lr:0:3.5~" << longDialogue << "\n";
                    // Short menu item with no table hash: MUST NOT wrap!
                    lf << "0x71000006\t" << shortMenu << "\n";
                }
                std::wstring cmd = L"\"" + builderExe + L"\" --labels \"" + tmpLbl +
                                   L"\" --wrap-by-table --out \"" + tmpOut + L"\"";
                STARTUPINFOW si{};
                si.cb = sizeof(si);
                PROCESS_INFORMATION pi{};
                std::vector<wchar_t> cmdBuf(cmd.begin(), cmd.end());
                cmdBuf.push_back(L'\0');
                const BOOL okSpawn = CreateProcessW(nullptr, cmdBuf.data(), nullptr, nullptr, FALSE,
                                                    CREATE_NO_WINDOW, nullptr, nullptr, &si, &pi);
                CHECK(okSpawn != FALSE);
                if (okSpawn) {
                    WaitForSingleObject(pi.hProcess, 15000);
                    DWORD exitCode = 999;
                    GetExitCodeProcess(pi.hProcess, &exitCode);
                    CloseHandle(pi.hThread);
                    CloseHandle(pi.hProcess);
                    CHECK(exitCode == 0u);
                }
                av::TextPack built;
                CHECK(built.loadBinary(tmpOut));
                CHECK(built.labelCount() == 6u);

                // story000 long dialogue wrapped top-to-bottom: "اسمعني" on Line 1 (before ~n~), "سيتي." on Line 2!
                const std::string storyLong(built.findLabelText(0x71000001u));
                const size_t storyNl = storyLong.find("~n~");
                CHECK(storyNl != std::string::npos);
                CHECK(storyLong.find(av::shaper::shapeVisualRtlUtf8("اسمعني")) < storyNl);
                CHECK(storyLong.find(av::shaper::shapeVisualRtlUtf8("سيتي")) > storyNl);

                // story000 short reply NOT needlessly split
                CHECK(std::string(built.findLabelText(0x71000002u)).find("~n~") == std::string::npos);

                // Excluded UI tables NEVER wrapped
                CHECK(std::string(built.findLabelText(0x71000003u)).find("~n~") == std::string::npos);
                CHECK(std::string(built.findLabelText(0x71000004u)).find("~n~") == std::string::npos);

                // Untagged ~lr: speech entry wrapped at 50 cols with leading ~lr:0:3.5~ intact!
                const std::string lrBuilt(built.findLabelText(0x71000005u));
                CHECK(lrBuilt.rfind("~lr:0:3.5~", 0) == 0u);
                CHECK(lrBuilt.find("~n~") != std::string::npos);

                // Short menu untouched
                CHECK(std::string(built.findLabelText(0x71000006u)) == av::shaper::shapeVisualRtlUtf8(shortMenu));

                DeleteFileW(tmpLbl.c_str());
                DeleteFileW(tmpOut.c_str());
            }
        }
    }

    // 18d. [P2] Harvester Buffer Size (4096B) & Clean Subtitle Speaker Prefix Stripping
    {
        static_assert(av::AsyncHarvester::kTextCap == 4096u);
        CHECK(av::AsyncHarvester::kTextCap == 4096u);

        const std::string visJason = av::shaper::shapeVisualRtlUtf8("جيسون");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~HC_0xFFAA00~" + visJason + ":~s~ Hold on, Lucia!") ==
              "Hold on, Lucia!");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~HC_0x00CCFF~Jason:~s~ Watch out!") == "Watch out!");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~y~Guard:~S~ Stop right there!") == "Stop right there!");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~HUD_COLOUR_NET_PLAYER10_DARK_ALT~Lucia:~s~ Let's move.") ==
              "Let's move.");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~r~Cop:~s~NoSpaceBody") == "NoSpaceBody");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("Plain English line.") == "Plain English line.");

        // Invalid / structural / empty-body prefixes stay untouched (fail-closed)
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~n~Header:~s~ Body") == "~n~Header:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~s~Reset:~s~ Body") == "~s~Reset:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~sl:0:1~Chunk:~s~ Body") == "~sl:0:1~Chunk:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~lr:0:1~Chunk:~s~ Body") == "~lr:0:1~Chunk:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~r~Two~n~Lines:~s~ Body") == "~r~Two~n~Lines:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~bad space~Spk:~s~ Body") == "~bad space~Spk:~s~ Body");
        CHECK(av::hooks::stripSubtitleSpeakerPrefix("~HC_0xFFAA00~Jason:~s~ ") == "~HC_0xFFAA00~Jason:~s~ ");
        const std::string overSpk = "~r~" + std::string(129u, 'X') + ":~s~ Body";
        CHECK(av::hooks::stripSubtitleSpeakerPrefix(overSpk) == overSpk);

        // End-to-end AsyncHarvester test: clean stripped English subtitle + >1500B multi-chunk ~sl:/~lr: label!
        const std::wstring harvLbl = avTestTempPath(L"av_test_v052_harv_lbl.tsv");
        const std::wstring harvSub = avTestTempPath(L"av_test_v052_harv_sub.tsv");
        DeleteFileW(harvLbl.c_str());
        DeleteFileW(harvSub.c_str());

        std::string longSpeechLabel = "~sl:0:2.5~First chunk of a long multi-part cutscene dialogue line.";
        for (int i = 0; i < 20; ++i) {
            longSpeechLabel += "~lr:0.15~Chunk #" + std::to_string(i) +
                               " continues the mission briefing with zero truncation at 512 bytes.";
        }
        CHECK(longSpeechLabel.size() > 1500u && longSpeechLabel.size() < 4000u);

        const std::string pollutedSub = "~HC_0xFFAA00~" + visJason + ":~s~ Stay down, Lucia!";
        const std::string alreadyArSub = "~HC_0xFFAA00~" + visJason + ":~s~ " + av::shaper::shapeVisualRtlUtf8("انبطح!");

        {
            av::AsyncHarvester harv;
            CHECK(harv.start(harvLbl, harvSub));
            CHECK(harv.tryPush(av::AsyncHarvester::Kind::Label, 0xCAFE0520u, longSpeechLabel.c_str()));
            CHECK(av::hooks::harvestUntranslatedSubtitle(harv, pollutedSub.c_str()));
            CHECK(av::hooks::harvestUntranslatedSubtitle(harv, "Plain missed subtitle."));
            CHECK(!av::hooks::harvestUntranslatedSubtitle(harv, alreadyArSub.c_str()));
            CHECK(!av::hooks::harvestUntranslatedSubtitle(harv, av::shaper::shapeVisualRtlUtf8("ترجمة جاهزة").c_str()));
            harv.stop(false);
            CHECK(harv.writtenCount() == 3u);
        }
        {
            std::ifstream lf(harvLbl, std::ios::binary);
            std::ostringstream ss;
            ss << lf.rdbuf();
            const std::string lblOut = ss.str();
            CHECK(lblOut.find("0xCAFE0520\t" + longSpeechLabel + "\n") != std::string::npos);
        }
        {
            std::ifstream sf(harvSub, std::ios::binary);
            std::ostringstream ss;
            ss << sf.rdbuf();
            const std::string subOut = ss.str();
            char expHash[32]{};
            std::snprintf(expHash, sizeof(expHash), "0x%016llX\t",
                          static_cast<unsigned long long>(av::fnv1a64("Stay down, Lucia!")));
            CHECK(subOut.find(std::string(expHash) + "Stay down, Lucia!\n") != std::string::npos);
            CHECK(subOut.find("Plain missed subtitle.\n") != std::string::npos);
            CHECK(subOut.find(visJason) == std::string::npos);  // Zero VisualRtl Arabic speaker pollution!
            CHECK(subOut.find("~HC_0xFFAA00~") == std::string::npos);
        }
        DeleteFileW(harvLbl.c_str());
        DeleteFileW(harvSub.c_str());
    }
}

// ---- 19. v0.5.3 Subtitle Whitespace-Trim Fallback & Specific TableHandle Preservation ---------
void testV053SubtitleTrimAndTableHandleFixes() {
    CHECK(std::string(av::kVersion) == "0.5.3");

    // 19a. [P1] TextPack::formatSubtitleMatch trims leading/trailing whitespace on exact miss
    //      for both plain subtitles AND speaker-prefixed split chunks (VisualRtl, Logical & AVPK v2)!
    {
        av::TextPack visPack;
        visPack.setShapingMode(av::shaper::ShapingMode::VisualRtl);
        visPack.addSpeakerName("Jason", "جيسون", av::shaper::ShapingMode::VisualRtl);
        visPack.addSubtitle("True.", "صحيح.", av::shaper::ShapingMode::VisualRtl);
        visPack.addSubtitle("Line one~n~Line two", "سطر أول~n~سطر ثاني", av::shaper::ShapingMode::VisualRtl);
        visPack.finalize();

        const std::string expTrueVis = av::shaper::shapeVisualRtlUtf8("صحيح.");
        const std::string expSpkTrueVis =
            expTrueVis + " ~HC_0xFFAA00~:" + av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~";
        const std::string expSpkMultiVis =
            av::shaper::shapeVisualRtlUtf8("سطر أول") + " ~HC_0xFFAA00~:" +
            av::shaper::shapeVisualRtlUtf8("جيسون") + "~s~~n~" +
            av::shaper::shapeVisualRtlUtf8("سطر ثاني");

        char out[512]{};
        // Direct plain subtitle: exact, trailing space ("True. "), leading space, tabs/CR/LF
        CHECK(visPack.formatSubtitleMatch("True.", out, sizeof(out)));
        CHECK(std::string(out) == expTrueVis);
        CHECK(visPack.formatSubtitleMatch("True. ", out, sizeof(out)));
        CHECK(std::string(out) == expTrueVis);
        CHECK(visPack.formatSubtitleMatch(" True.", out, sizeof(out)));
        CHECK(std::string(out) == expTrueVis);
        CHECK(visPack.formatSubtitleMatch("  \tTrue. \r\n", out, sizeof(out)));
        CHECK(std::string(out) == expTrueVis);
        CHECK(!visPack.formatSubtitleMatch("   ", out, sizeof(out)));
        CHECK(!visPack.formatSubtitleMatch("\t\r\n", out, sizeof(out)));

        // Speaker-prefixed split chunks with trailing/leading whitespace on body OR before color tag!
        CHECK(visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ True. ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueVis);
        CHECK(visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~S~   True.  ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueVis);
        CHECK(visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~\tTrue.\t", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueVis);
        CHECK(visPack.formatSubtitleMatch("  ~HC_0xFFAA00~Jason:~s~ True.  ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueVis);
        CHECK(visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Line one~n~Line two ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkMultiVis);
        CHECK(!visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~   ", out, sizeof(out)));
        CHECK(!visPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ Unknown chunk ", out, sizeof(out)));

        // Logical mode speaker-prefixed whitespace-padded chunk preserves exact tag & speaker order!
        av::TextPack logPack;
        logPack.setShapingMode(av::shaper::ShapingMode::Logical);
        logPack.addSpeakerName("Jason", "جيسون", av::shaper::ShapingMode::Logical);
        logPack.addSubtitle("True.", "صحيح.", av::shaper::ShapingMode::Logical);
        logPack.finalize();

        const std::string expSpkTrueLog =
            "~HC_0xFFAA00~" + av::shaper::shapeLogicalUtf8("جيسون") + ":~s~ " +
            av::shaper::shapeLogicalUtf8("صحيح.");
        CHECK(logPack.formatSubtitleMatch(" True. ", out, sizeof(out)));
        CHECK(std::string(out) == av::shaper::shapeLogicalUtf8("صحيح."));
        CHECK(logPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~ True. ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueLog);

        // AVPK v2 RAM-encrypted pack also matches trimmed plain & speaker-prefixed chunks cleanly!
        const std::wstring v2Path = avTestTempPath(L"av_test_v053_trim_v2.bin");
        DeleteFileW(v2Path.c_str());
        CHECK(visPack.saveBinaryEncrypted(v2Path));
        av::TextPack encPack;
        CHECK(encPack.loadBinary(v2Path));
        CHECK(encPack.isRamEncrypted());
        CHECK(encPack.formatSubtitleMatch("True. ", out, sizeof(out)));
        CHECK(std::string(out) == expTrueVis);
        CHECK(encPack.formatSubtitleMatch("~HC_0xFFAA00~Jason:~s~  True. ", out, sizeof(out)));
        CHECK(std::string(out) == expSpkTrueVis);
        DeleteFileW(v2Path.c_str());
    }

    // 19b. [P2] applyFindEntryHitHandles preserves/copies specific loaded table handles instead of
    //      downgrading *tableFoundOut to kAnyTextTableId, with exact refcount & SEH safety!
    {
        CHECK(!av::hooks::isSpecificTextTableHandle(0ull));
        CHECK(!av::hooks::isSpecificTextTableHandle(0xFFFFFFFF00000000ull));
        CHECK(!av::hooks::isSpecificTextTableHandle(0xFFFFFFFF12345678ull));
        CHECK(!av::hooks::isSpecificTextTableHandle(0x0000000100000000ull));
        CHECK(!av::hooks::isSpecificTextTableHandle(av::kAnyTextTableId));
        CHECK(av::hooks::isSpecificTextTableHandle(0x0000000112345678ull));

        constexpr uint64_t kSpecificA = 0x0000000112345678ull;
        constexpr uint64_t kSpecificB = 0x00000002AABBCCDDull;

        // 1. Primary LocalizedText::ResolveImpl path: *tableHandleInOut == *tableFoundOut == specific handle.
        //    MUST preserve both untouched with ZERO assign/release/addRef churn (net refcount = 0)!
        handle_mock::reset();
        uint64_t inSame = kSpecificA;
        uint64_t fdSame = kSpecificA;
        av::hooks::applyFindEntryHitHandles(&inSame, &fdSame,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inSame == kSpecificA);
        CHECK(fdSame == kSpecificA);
        CHECK(handle_mock::g_assignCalls == 0u);
        CHECK(handle_mock::g_releaseCalls == 0u);
        CHECK(handle_mock::g_addRefCalls == 0u);

        // 2. Specific *tableHandleInOut + invalid or kAnyTextTableId *tableFoundOut:
        //    MUST copy specific handle via TableHandleAssign (flags=0, +1 AddRef, 0 Release)!
        for (uint64_t initFound : {0ull, 0xFFFFFFFF00000000ull, av::kAnyTextTableId}) {
            handle_mock::reset();
            uint64_t inSpec = kSpecificA;
            uint64_t fdInit = initFound;
            av::hooks::applyFindEntryHitHandles(&inSpec, &fdInit,
                                                &handle_mock::mockTableHandleRelease,
                                                &handle_mock::mockTableHandleAssign);
            CHECK(inSpec == kSpecificA);
            CHECK(fdInit == kSpecificA);
            CHECK(handle_mock::g_assignCalls == 1u);
            CHECK(handle_mock::g_lastAssignFlags == 0u);
            CHECK(handle_mock::g_releaseCalls == 0u);
            CHECK(handle_mock::g_addRefCalls == 1u);
            CHECK(handle_mock::g_lastAddedVal == kSpecificA);
        }

        // 3. Specific *tableFoundOut + null/invalid/kAnyTextTableId *tableHandleInOut:
        //    MUST preserve existing specific *tableFoundOut untouched (never downgrade to kAnyTextTableId!),
        //    and initialize invalid *tableHandleInOut to that specific handle!
        handle_mock::reset();
        uint64_t inInvalid = 0ull;
        uint64_t fdKeep    = kSpecificB;
        av::hooks::applyFindEntryHitHandles(&inInvalid, &fdKeep,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(fdKeep == kSpecificB);
        CHECK(inInvalid == kSpecificB);
        CHECK(handle_mock::g_assignCalls == 0u);
        CHECK(handle_mock::g_releaseCalls == 0u);

        handle_mock::reset();
        uint64_t inAny  = av::kAnyTextTableId;
        uint64_t fdKeep2 = kSpecificB;
        av::hooks::applyFindEntryHitHandles(&inAny, &fdKeep2,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(inAny == av::kAnyTextTableId);
        CHECK(fdKeep2 == kSpecificB);
        CHECK(handle_mock::g_assignCalls == 0u);
        CHECK(handle_mock::g_releaseCalls == 0u);

        // 4. Fail-closed when assignFn == nullptr:
        //    (a) Different specific handles -> preserve prior specific *tableFoundOut (0 leak, 0 under-ref!).
        //    (b) Invalid *tableFoundOut + specific *tableHandleInOut -> fall back to kAnyTextTableId (never un-AddRef'd!).
        handle_mock::reset();
        uint64_t inNoAssign1 = kSpecificA;
        uint64_t fdNoAssign1 = kSpecificB;
        av::hooks::applyFindEntryHitHandles(&inNoAssign1, &fdNoAssign1,
                                            &handle_mock::mockTableHandleRelease, nullptr);
        CHECK(inNoAssign1 == kSpecificA);
        CHECK(fdNoAssign1 == kSpecificB);
        CHECK(handle_mock::g_releaseCalls == 0u);

        uint64_t inNoAssign2 = kSpecificA;
        uint64_t fdNoAssign2 = 0ull;
        av::hooks::applyFindEntryHitHandles(&inNoAssign2, &fdNoAssign2,
                                            &handle_mock::mockTableHandleRelease, nullptr);
        CHECK(inNoAssign2 == kSpecificA);
        CHECK(fdNoAssign2 == av::kAnyTextTableId);

        // 5. Aliasing (tableHandleInOut == tableFoundOut): specific preserved, invalid -> kAnyTextTableId!
        handle_mock::reset();
        uint64_t aliasSpec = kSpecificA;
        av::hooks::applyFindEntryHitHandles(&aliasSpec, &aliasSpec,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(aliasSpec == kSpecificA);
        CHECK(handle_mock::g_assignCalls == 0u && handle_mock::g_releaseCalls == 0u);

        uint64_t aliasZero = 0ull;
        av::hooks::applyFindEntryHitHandles(&aliasZero, &aliasZero,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssign);
        CHECK(aliasZero == av::kAnyTextTableId);

        // 6. SEH resilience when assignFn faults:
        //    (a) Fault before write -> prior specific handle preserved; invalid handle falls back to kAnyTextTableId!
        //    (b) Fault after invalidating *tableFoundOut -> safely restored to kAnyTextTableId!
        uint64_t inCrash = kSpecificA;
        uint64_t fdCrashKeep = kSpecificB;
        av::hooks::applyFindEntryHitHandles(&inCrash, &fdCrashKeep,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssignCrash);
        CHECK(fdCrashKeep == kSpecificB);

        uint64_t fdCrashInv = 0ull;
        av::hooks::applyFindEntryHitHandles(&inCrash, &fdCrashInv,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssignCrash);
        CHECK(fdCrashInv == av::kAnyTextTableId);

        uint64_t fdCrashCleared = kSpecificB;
        av::hooks::applyFindEntryHitHandles(&inCrash, &fdCrashCleared,
                                            &handle_mock::mockTableHandleRelease,
                                            &handle_mock::mockTableHandleAssignClearThenCrash);
        CHECK(fdCrashCleared == av::kAnyTextTableId);
    }
}

}  // namespace

int main() {
    testUtf8Codec();
    testArabicContextualShaping();
    testVisualRtlAndRageMarkup();
    testScaleformBidiUtf16();
    testConfigTextPackAndHarvester();
    testGdiArabicFontExtraction();
    testGameBinaryProloguesReadOnly();
    testDllLoadFreePinnedSmoke();
    testScaleformCompositeFontInjector();
    testTextMetaDataStoreDumper();
    testPhase3ShaperUpgrades();
    testAvpackBuilderAndLayering();
    testFullGameTableDumper();
    testPackCryptoAndAvpkV2();
    testLayer2RamEncryptionAndHostBinding();
    testSubstitutionsAndSubRingCap();
    testV051RootCauseFixes();
    testV052StoryCutsceneAndShaperFixes();
    testV053SubtitleTrimAndTableHandleFixes();
    std::printf("ArabicVice v%s unit tests: %d passed, %d failed\n", av::kVersion, g_passed, g_failed);
    return (g_failed == 0) ? 0 : 1;
}
