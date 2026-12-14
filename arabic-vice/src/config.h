#pragma once
// ArabicVice - Strict INI Configuration Loader & Atomic Writer
#include <string>
#include <string_view>

#include "arabic_shaper.h"

namespace av {

struct Config {
    bool                enabled            = true;
    bool                translateMenus     = true;
    bool                translateSubtitles  = true;   // Default 1 for native Arabic subtitles; set 0 only if using external HijaziSubs.asi
    shaper::ShapingMode shapingMode        = shaper::ShapingMode::VisualRtl;
    bool                stripDiacritics    = false;
    bool                dumpUntranslated    = false;
    bool                dumpAllLoadedTables = false; // Opt-in RAGE 9 SwissTable snapshot walker -> dumped_gxt2_all.tsv (default 0)
    bool                dumpAllGameTables   = false; // Opt-in full-game streaming table dumper -> dumped_gxt2_complete.tsv (default 0)
    uint64_t            fullDumpBootDelayMs = 30000ull; // Post-world-load delay (ms) before DumpAllGameTables starts (default 30000)
    bool                probeFonts          = false; // Phase-0 read-only Scaleform FontLib probe (default 0)
    bool                debugLog           = false;
    bool                injectFonts        = true;   // Phase-1 in-RAM Scaleform Composite Render::Font Arabic injector
    std::string         fontName           = "Tahoma";
    std::string         fontPath;                    // Optional custom .ttf path (relative to mods\ArabicVice\ or absolute)
};

Config parseConfigText(std::string_view text);
std::string serializeConfig(const Config& cfg);
Config loadConfigFile(const std::wstring& iniPath);
bool saveConfigFileAtomic(const std::wstring& iniPath, const Config& cfg);

}  // namespace av
