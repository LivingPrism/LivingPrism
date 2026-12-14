// ArabicVice - Offline AVPK Binary Pack Compiler (avpack_builder.exe)
// Compiles UTF-8 Arabic TSV dictionaries into pre-shaped immutable AVPK binary packs
// using the exact same arabic_shaper + TextPack engine linked into ArabicVice.dll.
//
// Usage:
//   avpack_builder --labels <tsv> [--labels <tsv2> ...] [--subtitles <tsv> ...]
//                  [--wrap-cols <N>] [--wrap-by-table] [--mode visual|logical]
//                  [--strip-diacritics] [--encrypt] [--bind-host] [--brand <text>]
//                  --out <arabic_pack.bin>
#include <windows.h>

#include <charconv>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

#include "arabic_shaper.h"
#include "pack_crypto.h"
#include "text_pack.h"
#include "version.h"

namespace {

std::wstring utf8ToWide(std::string_view s) {
    if (s.empty()) return {};
    const int need = MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), nullptr, 0);
    if (need <= 0) return {};
    std::wstring w(static_cast<size_t>(need), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, s.data(), static_cast<int>(s.size()), w.data(), need);
    return w;
}

std::string_view trimSv(std::string_view sv) noexcept {
    while (!sv.empty() && (sv.front() == ' ' || sv.front() == '\t' || sv.front() == '\r' || sv.front() == '\n')) {
        sv.remove_prefix(1);
    }
    while (!sv.empty() && (sv.back() == ' ' || sv.back() == '\t' || sv.back() == '\r' || sv.back() == '\n')) {
        sv.remove_suffix(1);
    }
    return sv;
}

bool parseSizeT(std::string_view sv, size_t& out) noexcept {
    sv = trimSv(sv);
    if (sv.empty()) return false;
    size_t v = 0;
    const auto [ptr, ec] = std::from_chars(sv.data(), sv.data() + sv.size(), v);
    if (ec != std::errc{} || ptr != sv.data() + sv.size()) return false;
    out = v;
    return true;
}

bool parseHex32(std::string_view sv, uint32_t& out) noexcept {
    sv = trimSv(sv);
    if (sv.size() < 3 || sv[0] != '0' || (sv[1] != 'x' && sv[1] != 'X')) return false;
    uint32_t v = 0;
    const auto [ptr, ec] = std::from_chars(sv.data() + 2, sv.data() + sv.size(), v, 16);
    if (ec != std::errc{} || ptr != sv.data() + sv.size()) return false;
    out = v;
    return true;
}

// Per-table logical RTL wrap width policy for --wrap-by-table:
//   - Subtitles / dialogue tables -> 50 visual cols
//   - Phone / WhatUp / social tables -> 32 visual cols
//   - Long help/tutorial boxes inside global (0xDB982272) -> 40 visual cols
//   - Short UI/Menu/Settings headers -> 0 (unwrapped)
size_t inferWrapColsForTable(uint32_t tableHash, std::string_view text) noexcept {
    switch (tableHash) {
        case 0xB72C255Cu:  // WhatUp / Phone social messages
            return 32u;
        case 0x257E5BACu:  // Jason dialogue
        case 0x2FE5AF54u:  // Lucia dialogue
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
        case 0xA4A6F907u:
        case 0xF77CB3D5u:
        case 0xBCF96775u:
        case 0xB6BFA14Bu:
        case 0xCDB3AC8Fu:
            return 50u;
        case 0xDB982272u:  // global: wrap only help/tutorial paragraphs, keep short menu headers unwrapped
            if (text.find("~INPUT_") != std::string_view::npos || text.size() >= 110u) {
                return 40u;
            }
            return 0u;
        default:
            return 0u;
    }
}

void splitTsvColumns(std::string_view line, std::vector<std::string_view>& cols) {
    cols.clear();
    size_t start = 0;
    while (start <= line.size()) {
        const size_t tab = line.find('\t', start);
        if (tab == std::string_view::npos) {
            cols.push_back(line.substr(start));
            break;
        }
        cols.push_back(line.substr(start, tab - start));
        start = tab + 1;
    }
}

void printUsage() {
    std::printf(
        "ArabicVice AVPK Offline Pack Compiler v%s\n"
        "Usage:\n"
        "  avpack_builder --labels <file.tsv> [--labels <file2.tsv> ...]\n"
        "                 [--subtitles <subs.tsv> ...]\n"
        "                 [--wrap-cols <N>] [--wrap-by-table]\n"
        "                 [--mode visual|logical] [--strip-diacritics]\n"
        "                 [--encrypt] [--bind-host] [--brand \"By LivingPrism\"]\n"
        "                 --out <arabic_pack.bin>\n",
        av::kVersion);
}

}  // namespace

int main(int argc, char** argv) {
    std::vector<std::string> labelFiles;
    std::vector<std::string> subFiles;
    std::string outPathUtf8;
    size_t defaultWrapCols = 0;
    bool wrapByTable = false;
    bool stripDiacritics = false;
    bool encryptV2 = false;
    bool bindHost = false;
    std::string brandTag = av::TextPack::kDefaultBrand;
    av::shaper::ShapingMode mode = av::shaper::ShapingMode::VisualRtl;

    for (int i = 1; i < argc; ++i) {
        const std::string_view arg(argv[i]);
        if (arg == "--help" || arg == "-h") {
            printUsage();
            return 0;
        } else if (arg == "--labels" && i + 1 < argc) {
            labelFiles.emplace_back(argv[++i]);
        } else if (arg == "--subtitles" && i + 1 < argc) {
            subFiles.emplace_back(argv[++i]);
        } else if (arg == "--out" && i + 1 < argc) {
            outPathUtf8 = argv[++i];
        } else if (arg == "--wrap-cols" && i + 1 < argc) {
            if (!parseSizeT(argv[++i], defaultWrapCols)) {
                std::fprintf(stderr, "ERROR: invalid --wrap-cols value\n");
                return 2;
            }
        } else if (arg == "--wrap-by-table") {
            wrapByTable = true;
        } else if (arg == "--strip-diacritics") {
            stripDiacritics = true;
        } else if (arg == "--encrypt") {
            encryptV2 = true;
        } else if (arg == "--bind-host") {
            bindHost = true;
            encryptV2 = true;
        } else if (arg == "--brand" && i + 1 < argc) {
            brandTag = argv[++i];
        } else if (arg == "--mode" && i + 1 < argc) {
            const std::string_view m(argv[++i]);
            if (m == "logical") mode = av::shaper::ShapingMode::Logical;
            else if (m == "visual" || m == "visualrtl") mode = av::shaper::ShapingMode::VisualRtl;
            else {
                std::fprintf(stderr, "ERROR: unknown --mode '%s' (expected visual or logical)\n", argv[i]);
                return 2;
            }
        } else {
            std::fprintf(stderr, "ERROR: unknown or incomplete argument '%s'\n", argv[i]);
            printUsage();
            return 2;
        }
    }

    if (outPathUtf8.empty() || (labelFiles.empty() && subFiles.empty())) {
        std::fprintf(stderr, "ERROR: --out and at least one --labels or --subtitles file are required.\n");
        printUsage();
        return 2;
    }
    if (encryptV2) {
        const std::string_view reqPrefix = av::TextPack::kRequiredBrandPrefix;
        if (brandTag.size() < reqPrefix.size() || brandTag.size() > 31u ||
            brandTag.compare(0, reqPrefix.size(), reqPrefix) != 0) {
            std::fprintf(stderr, "ERROR: --brand must start with '%s' and be <= 31 bytes.\n",
                         av::TextPack::kRequiredBrandPrefix);
            return 2;
        }
    }

    const uint64_t t0 = GetTickCount64();
    av::TextPack pack;
    pack.setShapingMode(mode);

    size_t loadedLabelRows = 0;
    size_t loadedSubRows   = 0;
    size_t wrappedCount    = 0;
    std::vector<std::string_view> cols;

    for (const std::string& lf : labelFiles) {
        const std::wstring wpath = utf8ToWide(lf);
        std::ifstream in(wpath, std::ios::binary);
        if (!in) {
            std::fprintf(stderr, "ERROR: failed to open labels file: %s\n", lf.c_str());
            return 1;
        }
        std::string line;
        bool first = true;
        while (std::getline(in, line)) {
            if (!line.empty() && line.back() == '\r') line.pop_back();
            if (first) {
                first = false;
                if (line.size() >= 3 && static_cast<unsigned char>(line[0]) == 0xEF &&
                    static_cast<unsigned char>(line[1]) == 0xBB &&
                    static_cast<unsigned char>(line[2]) == 0xBF) {
                    line.erase(0, 3);
                }
            }
            const std::string_view sv = trimSv(line);
            if (sv.empty() || sv.front() == '#' || sv.front() == ';') continue;

            splitTsvColumns(line, cols);
            if (cols.size() < 2) continue;

            const std::string_view key = trimSv(cols[0]);
            const std::string_view val = trimSv(cols[1]);
            if (key.empty() || val.empty()) continue;
            if (key == "hash" || key == "label" || key == "key" || key == "english_label") continue;

            const uint32_t hash = av::parseLabelKeyHash(key);
            if (hash == 0u) continue;

            // Optional 4th column: explicit wrapCols integer OR 0xTABLEHASH (when --wrap-by-table).
            size_t rowWrap = defaultWrapCols;
            if (cols.size() >= 4) {
                const std::string_view col4 = trimSv(cols[3]);
                size_t explicitCols = 0;
                uint32_t tblHash = 0;
                if (parseSizeT(col4, explicitCols)) {
                    rowWrap = explicitCols;
                } else if (wrapByTable && parseHex32(col4, tblHash)) {
                    rowWrap = inferWrapColsForTable(tblHash, val);
                }
            } else if (wrapByTable && cols.size() >= 3) {
                uint32_t tblHash = 0;
                if (parseHex32(cols[2], tblHash)) {
                    rowWrap = inferWrapColsForTable(tblHash, val);
                }
            }

            if (rowWrap > 0 && mode == av::shaper::ShapingMode::VisualRtl) {
                ++wrappedCount;
            }
            pack.addLabel(hash, val, mode, stripDiacritics, rowWrap);
            ++loadedLabelRows;
        }
    }

    for (const std::string& sf : subFiles) {
        const std::wstring wpath = utf8ToWide(sf);
        std::ifstream in(wpath, std::ios::binary);
        if (!in) {
            std::fprintf(stderr, "ERROR: failed to open subtitles file: %s\n", sf.c_str());
            return 1;
        }
        const size_t subWrap = (defaultWrapCols > 0) ? defaultWrapCols : (wrapByTable ? 50u : 0u);
        std::ostringstream ss;
        ss << in.rdbuf();
        const size_t n = pack.loadSubtitlesTsvText(ss.str(), mode, stripDiacritics, subWrap);
        loadedSubRows += n;
        if (subWrap > 0 && mode == av::shaper::ShapingMode::VisualRtl) {
            wrappedCount += n;
        }
    }

    pack.finalize();
    const std::wstring outW = utf8ToWide(outPathUtf8);
    const bool saved = encryptV2 ? pack.saveBinaryEncrypted(outW, brandTag, bindHost) : pack.saveBinary(outW);
    if (!saved) {
        std::fprintf(stderr, "ERROR: failed to write AVPK %s binary pack: %s\n",
                     encryptV2 ? "v2 (encrypted)" : "v1", outPathUtf8.c_str());
        return 1;
    }

    // Mandatory round-trip load + MAC verification before exiting 0!
    // For --bind-host offline self-verification, pass the matching challenge responder locally;
    // at runtime ArabicVice.dll always resolves livingprism_pack_handshake strictly from the host process!
    av::TextPack verify;
    const av::crypto::HostHandshakeFn verifyCb =
        bindHost ? &av::crypto::computeHostHandshakeResponse : nullptr;
    if (!verify.loadBinary(outW, verifyCb)) {
        std::fprintf(stderr, "ERROR: round-trip loadBinary verification FAILED for: %s\n", outPathUtf8.c_str());
        return 1;
    }
    const uint32_t expectedVer = encryptV2 ? 2u : 1u;
    if (verify.labelCount() != pack.labelCount() ||
        verify.subtitleCount() != pack.subtitleCount() ||
        verify.shapingMode() != pack.shapingMode() ||
        verify.arenaBytes() != pack.arenaBytes() ||
        verify.loadedVersion() != expectedVer ||
        verify.isRamEncrypted() != encryptV2 ||
        verify.isHostBound() != bindHost ||
        (encryptV2 && verify.loadedBrand() != brandTag)) {
        std::fprintf(stderr, "ERROR: round-trip verification mismatch!\n");
        return 1;
    }

    WIN32_FILE_ATTRIBUTE_DATA fad{};
    uint64_t fileBytes = 0;
    if (GetFileAttributesExW(outW.c_str(), GetFileExInfoStandard, &fad)) {
        fileBytes = (static_cast<uint64_t>(fad.nFileSizeHigh) << 32) | fad.nFileSizeLow;
    }
    const uint64_t elapsedMs = GetTickCount64() - t0;

    if (encryptV2) {
        std::printf(
            "AVPK v2 OK: out=%s brand='%s' host_bound=%d ram_enc=1 mode=%s labels=%zu (rows=%zu) subtitles=%zu (rows=%zu) "
            "wrapped=%zu arena=%zu B file=%llu B elapsed=%llu ms (MAC+on-demand round-trip VERIFIED)\n",
            outPathUtf8.c_str(), verify.loadedBrand().c_str(), bindHost ? 1 : 0,
            (mode == av::shaper::ShapingMode::Logical ? "logical" : "visual"),
            verify.labelCount(), loadedLabelRows,
            verify.subtitleCount(), loadedSubRows,
            wrappedCount, verify.arenaBytes(),
            static_cast<unsigned long long>(fileBytes),
            static_cast<unsigned long long>(elapsedMs));
    } else {
        std::printf(
            "AVPK v1 OK: out=%s mode=%s labels=%zu (rows=%zu) subtitles=%zu (rows=%zu) "
            "wrapped=%zu arena=%zu B file=%llu B elapsed=%llu ms (round-trip VERIFIED)\n",
            outPathUtf8.c_str(),
            (mode == av::shaper::ShapingMode::Logical ? "logical" : "visual"),
            verify.labelCount(), loadedLabelRows,
            verify.subtitleCount(), loadedSubRows,
            wrappedCount, verify.arenaBytes(),
            static_cast<unsigned long long>(fileBytes),
            static_cast<unsigned long long>(elapsedMs));
    }
    return 0;
}
