// ArabicVice - Strict INI Configuration Loader & Atomic Writer
#include "config.h"

#include <windows.h>
#include <cctype>
#include <fstream>
#include <sstream>

#include "version.h"

namespace av {
namespace {

std::string trim(std::string_view sv) {
    size_t a = 0;
    while (a < sv.size() && std::isspace(static_cast<unsigned char>(sv[a]))) ++a;
    size_t b = sv.size();
    while (b > a && std::isspace(static_cast<unsigned char>(sv[b - 1]))) --b;
    return std::string(sv.substr(a, b - a));
}

std::string lowerAscii(std::string s) {
    for (char& c : s) {
        c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    }
    return s;
}

std::string stripComment(std::string_view raw) {
    const size_t pos = raw.find_first_of(";#");
    return trim((pos == std::string_view::npos) ? raw : raw.substr(0, pos));
}

bool parseBool(const std::string& val, bool def) {
    const std::string low = lowerAscii(trim(val));
    if (low == "1" || low == "true" || low == "yes" || low == "on")  return true;
    if (low == "0" || low == "false" || low == "no" || low == "off") return false;
    return def;
}

}  // namespace

Config parseConfigText(std::string_view text) {
    Config cfg{};
    std::istringstream in{std::string(text)};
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
        const std::string clean = stripComment(line);
        if (clean.empty() || clean.front() == '[') continue;
        const size_t eq = clean.find('=');
        if (eq == std::string::npos) continue;
        const std::string key = lowerAscii(trim(clean.substr(0, eq)));
        const std::string val = trim(clean.substr(eq + 1));

        if (key == "enabled")                 cfg.enabled = parseBool(val, cfg.enabled);
        else if (key == "translatemenus")     cfg.translateMenus = parseBool(val, cfg.translateMenus);
        else if (key == "translatesubtitles") cfg.translateSubtitles = parseBool(val, cfg.translateSubtitles);
        else if (key == "stripdiacritics")    cfg.stripDiacritics = parseBool(val, cfg.stripDiacritics);
        else if (key == "dumpuntranslated")    cfg.dumpUntranslated = parseBool(val, cfg.dumpUntranslated);
        else if (key == "dumpallloadedtables") cfg.dumpAllLoadedTables = parseBool(val, cfg.dumpAllLoadedTables);
        else if (key == "dumpallgametables")   cfg.dumpAllGameTables = parseBool(val, cfg.dumpAllGameTables);
        else if (key == "fulldumpbootdelayms") {
            if (!val.empty()) {
                bool allDigits = true;
                for (char c : val) {
                    if (c < '0' || c > '9') { allDigits = false; break; }
                }
                if (allDigits) {
                    try {
                        const unsigned long long ms = std::stoull(val);
                        cfg.fullDumpBootDelayMs = (ms <= 600000ull) ? static_cast<uint64_t>(ms) : 600000ull;
                    } catch (...) {}
                }
            }
        }
        else if (key == "probefonts")          cfg.probeFonts = parseBool(val, cfg.probeFonts);
        else if (key == "debuglog")           cfg.debugLog = parseBool(val, cfg.debugLog);
        else if (key == "injectfonts")        cfg.injectFonts = parseBool(val, cfg.injectFonts);
        else if (key == "shapingmode") {
            const std::string low = lowerAscii(val);
            if (low == "logical") cfg.shapingMode = shaper::ShapingMode::Logical;
            else if (low == "visual" || low == "visualrtl") cfg.shapingMode = shaper::ShapingMode::VisualRtl;
        } else if (key == "fontname") {
            if (!val.empty()) cfg.fontName = val;
        } else if (key == "fontpath") {
            cfg.fontPath = val;
        }
    }
    return cfg;
}

std::string serializeConfig(const Config& cfg) {
    auto b = [](bool v) { return v ? "1" : "0"; };
    std::ostringstream out;
    out << "; " << kProductTitle << "\n"
        << "; Pre-boot native Arabic localization module (mods\\ArabicVice.dll).\n"
        << "; Zero FPS impact: O(1) immutable hash lookup on hot path, async background harvester.\n\n"
        << "[General]\n"
        << "Enabled = " << b(cfg.enabled) << "\n"
        << "TranslateMenus = " << b(cfg.translateMenus) << "\n"
        << "; Set 0 only if using external HijaziSubs.asi; 1 translates subtitles natively in-engine\n"
        << "TranslateSubtitles = " << b(cfg.translateSubtitles) << "\n"
        << "; ShapingMode: visual (GTA V battle-tested visual RTL) | logical (native Scaleform BiDi)\n"
        << "ShapingMode = " << (cfg.shapingMode == shaper::ShapingMode::Logical ? "logical" : "visual") << "\n"
        << "StripDiacritics = " << b(cfg.stripDiacritics) << "\n\n"
        << "[Font]\n"
        << "; In-RAM Scaleform Composite Render::Font Arabic glyph injector (1 = on, 0 = off)\n"
        << "InjectFonts = " << b(cfg.injectFonts) << "\n"
        << "; TrueType font family fallback (e.g. Tahoma, Segoe UI, Arial) or custom .ttf path\n"
        << "FontName = " << cfg.fontName << "\n"
        << "FontPath = " << cfg.fontPath << "\n\n"
        << "[Diagnostics]\n"
        << "; Background harvester writes untranslated_labels.tsv (& untranslated_subtitles.tsv when TranslateSubtitles = 1) (0 = off)\n"
        << "DumpUntranslated = " << b(cfg.dumpUntranslated) << "\n"
        << "; Opt-in 3-pass RAGE 9 TextMetaDataStore SwissTable snapshot -> dumped_gxt2_all.tsv (0 = off)\n"
        << "DumpAllLoadedTables = " << b(cfg.dumpAllLoadedTables) << "\n"
        << "; Opt-in full-game CStreaming GXT2 table dumper -> dumped_gxt2_complete.tsv (0 = off)\n"
        << "DumpAllGameTables = " << b(cfg.dumpAllGameTables) << "\n"
        << "; Post-world-load delay (ms) before DumpAllGameTables begins streaming waves (default 30000)\n"
        << "FullDumpBootDelayMs = " << cfg.fullDumpBootDelayMs << "\n"
        << "; Phase-0 read-only Scaleform FontLib probe -> ArabicVice.log (0 = off)\n"
        << "ProbeFonts = " << b(cfg.probeFonts) << "\n"
        << "DebugLog = " << b(cfg.debugLog) << "\n";
    return out.str();
}

Config loadConfigFile(const std::wstring& iniPath) {
    std::ifstream in(iniPath, std::ios::binary);
    if (!in) {
        const Config def{};
        (void)saveConfigFileAtomic(iniPath, def);
        return def;
    }
    std::ostringstream ss;
    ss << in.rdbuf();
    return parseConfigText(ss.str());
}

bool saveConfigFileAtomic(const std::wstring& iniPath, const Config& cfg) {
    const std::wstring tmpPath = iniPath + L".tmp";
    const std::string data = serializeConfig(cfg);
    {
        std::ofstream out(tmpPath, std::ios::binary | std::ios::trunc);
        if (!out) return false;
        out.write(data.data(), static_cast<std::streamsize>(data.size()));
        out.flush();
        const bool ok = out.good();
        out.close();
        if (!ok || out.fail()) {
            DeleteFileW(tmpPath.c_str());
            return false;
        }
    }
    if (!MoveFileExW(tmpPath.c_str(), iniPath.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        DeleteFileW(tmpPath.c_str());
        return false;
    }
    return true;
}

}  // namespace av
