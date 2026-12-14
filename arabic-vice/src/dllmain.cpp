// ArabicVice - Pre-Boot DLL Entrypoint, Asset Loader & GTA VI 1.0.2.1 Image Watcher
// Loads via Larp's mods\*.dll pre-boot loader BEFORE game_scarlett_master.exe starts Scaleform.
#include <windows.h>
#include <share.h>

#include <atomic>
#include <cstdarg>
#include <cstdio>
#include <mutex>
#include <string>

#include "config.h"
#include "gdi_font.h"
#include "hooks.h"
#include "scaleform_font.h"
#include "text_pack.h"
#include "version.h"

namespace av {
namespace {

HMODULE               g_self = nullptr;
std::wstring          g_modDir;
std::wstring          g_dataDir;
FILE*                 g_logFile = nullptr;
std::mutex            g_logMtx;

Config                   g_cfg;
TextPack                 g_pack;
font::ArabicGlyphTable   g_glyphs;
sf::ArabicFontBankCache  g_fontBankCache;
AsyncHarvester           g_harvester;
std::atomic<bool>        g_shuttingDown{false};
std::atomic<HANDLE>      g_readyEvent{nullptr};

void signalReadyEvent() noexcept {
    if (HANDLE ev = g_readyEvent.load(std::memory_order_acquire)) {
        SetEvent(ev);
    }
}

struct ReadySignalGuard {
    ~ReadySignalGuard() noexcept {
        signalReadyEvent();
    }
};

std::wstring moduleDirDynamic(HMODULE mod) {
    std::wstring buf(260, L'\0');
    for (;;) {
        SetLastError(ERROR_SUCCESS);
        const DWORD cap = static_cast<DWORD>(buf.size());
        const DWORD len = GetModuleFileNameW(mod, buf.data(), cap);
        if (len == 0) return L".\\";
        if (len < cap - 1 && GetLastError() != ERROR_INSUFFICIENT_BUFFER) {
            buf.resize(len);
            break;
        }
        if (buf.size() >= 32768) {
            buf.resize(len < cap ? len : cap);
            break;
        }
        buf.resize(buf.size() * 2);
    }
    const size_t slash = buf.find_last_of(L"\\/");
    return (slash == std::wstring::npos) ? L".\\" : buf.substr(0, slash + 1);
}

std::wstring utf8ToWide(const std::string& utf8) {
    if (utf8.empty()) return {};
    const int need = MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(), static_cast<int>(utf8.size()), nullptr, 0);
    if (need <= 0) return {};
    std::wstring out(static_cast<size_t>(need), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(), static_cast<int>(utf8.size()), out.data(), need);
    return out;
}

std::string wideToUtf8(const std::wstring& w) {
    if (w.empty()) return {};
    const int need = WideCharToMultiByte(CP_UTF8, 0, w.c_str(), static_cast<int>(w.size()), nullptr, 0, nullptr, nullptr);
    if (need <= 0) return {};
    std::string out(static_cast<size_t>(need), '\0');
    WideCharToMultiByte(CP_UTF8, 0, w.c_str(), static_cast<int>(w.size()), out.data(), need, nullptr, nullptr);
    return out;
}

void avLog(const char* fmt, ...) {
    std::lock_guard<std::mutex> lk(g_logMtx);
    if (!g_logFile) return;
    SYSTEMTIME st{};
    GetLocalTime(&st);
    std::fprintf(g_logFile, "[%02u:%02u:%02u.%03u] ", st.wHour, st.wMinute, st.wSecond, st.wMilliseconds);
    va_list ap;
    va_start(ap, fmt);
    std::vfprintf(g_logFile, fmt, ap);
    va_end(ap);
    std::fputc('\n', g_logFile);
    std::fflush(g_logFile);
}

void closeLogFile() {
    std::lock_guard<std::mutex> lk(g_logMtx);
    if (g_logFile) {
        std::fflush(g_logFile);
        std::fclose(g_logFile);
        g_logFile = nullptr;
    }
}

bool fileExists(const std::wstring& p) {
    const DWORD a = GetFileAttributesW(p.c_str());
    return a != INVALID_FILE_ATTRIBUTES && !(a & FILE_ATTRIBUTE_DIRECTORY);
}

DWORD WINAPI bootWatcherThread(LPVOID) {
    // Guaranteed to signal g_readyEvent on EVERY exit path (disabled, timed out, shutting down, or hooked).
    ReadySignalGuard readyGuard;

    g_modDir  = moduleDirDynamic(g_self);
    g_dataDir = g_modDir + L"ArabicVice\\";
    CreateDirectoryW(g_dataDir.c_str(), nullptr);

    const std::wstring logPath = g_dataDir + L"ArabicVice.log";
    g_logFile = _wfsopen(logPath.c_str(), L"w", _SH_DENYNO);

    const std::wstring iniPath = g_dataDir + L"ArabicVice.ini";
    g_cfg = loadConfigFile(iniPath);

    avLog("Started %s", kProductTitle);
    avLog("Config: Enabled=%d TranslateMenus=%d TranslateSubtitles=%d InjectFonts=%d ShapingMode=%s DumpUntranslated=%d DumpAllLoadedTables=%d DumpAllGameTables=%d ProbeFonts=%d",
          g_cfg.enabled ? 1 : 0, g_cfg.translateMenus ? 1 : 0, g_cfg.translateSubtitles ? 1 : 0,
          g_cfg.injectFonts ? 1 : 0,
          g_cfg.shapingMode == shaper::ShapingMode::Logical ? "logical" : "visual",
          g_cfg.dumpUntranslated ? 1 : 0, g_cfg.dumpAllLoadedTables ? 1 : 0,
          g_cfg.dumpAllGameTables ? 1 : 0, g_cfg.probeFonts ? 1 : 0);

    if (!g_cfg.enabled) {
        avLog("Disabled in ArabicVice.ini — standing down with 0 hooks installed.");
        closeLogFile();
        return 0;
    }

    // 1. Load pre-shaped immutable TextPack BEFORE game starts!
    g_pack.setShapingMode(g_cfg.shapingMode);
    const std::wstring binPackPath      = g_dataDir + L"arabic_pack.bin";
    const std::wstring starterLabelPath = g_dataDir + L"arabic_labels_starter.tsv";
    const std::wstring userLabelPath    = g_dataDir + L"arabic_labels.tsv";
    const std::wstring starterSubPath   = g_dataDir + L"arabic_subtitles_starter.tsv";
    const std::wstring userSubPath      = g_dataDir + L"arabic_subtitles.tsv";

    const bool binPackPresent = fileExists(binPackPath);
    const uint64_t tPack0 = GetTickCount64();
    if (binPackPresent && g_pack.loadBinary(binPackPath)) {
        const uint64_t loadMs = GetTickCount64() - tPack0;
        const size_t baseL = g_pack.labelCount();
        const size_t baseS = g_pack.subtitleCount();
        if (g_pack.loadedVersion() == 2u) {
            avLog("[AVPK v2 verified: brand='%s', labels=%zu, subtitles=%zu, ram_encrypted=%d, host_bound=%d, ms=%llu]",
                  g_pack.loadedBrand().c_str(), baseL, baseS,
                  g_pack.isRamEncrypted() ? 1 : 0, g_pack.isHostBound() ? 1 : 0,
                  static_cast<unsigned long long>(loadMs));
        }
        const bool hasUserL = fileExists(userLabelPath);
        const bool hasUserS = fileExists(userSubPath);
        if (hasUserL || hasUserS) {
            g_pack.unfinalizeForOverride();
            const size_t ovL = hasUserL ? g_pack.loadLabelsTsvFile(userLabelPath, g_pack.shapingMode(), g_cfg.stripDiacritics) : 0;
            const size_t ovS = hasUserS ? g_pack.loadSubtitlesTsvFile(userSubPath, g_pack.shapingMode(), g_cfg.stripDiacritics) : 0;
            g_pack.finalize();
            avLog("Loaded compact binary pack v%u (%zu L, %zu S) + layered user TSV overrides (+%zu L, +%zu S) -> %zu labels, %zu subtitles (%zu B arena)",
                  g_pack.loadedVersion(), baseL, baseS, ovL, ovS, g_pack.labelCount(), g_pack.subtitleCount(), g_pack.arenaBytes());
        } else {
            avLog("Loaded compact binary pack v%u: %zu labels, %zu subtitles (%zu bytes arena, %llums)",
                  g_pack.loadedVersion(), baseL, baseS, g_pack.arenaBytes(), static_cast<unsigned long long>(loadMs));
        }
    } else {
        if (binPackPresent) {
            avLog("WARNING: binary pack rejected (corrupted, tampered, or invalid AVPK signature): arabic_pack.bin");
        }
        const size_t nStarterL = g_pack.loadLabelsTsvFile(starterLabelPath, g_cfg.shapingMode, g_cfg.stripDiacritics);
        const size_t nUserL    = g_pack.loadLabelsTsvFile(userLabelPath,    g_cfg.shapingMode, g_cfg.stripDiacritics);
        const size_t nStarterS = g_pack.loadSubtitlesTsvFile(starterSubPath, g_cfg.shapingMode, g_cfg.stripDiacritics);
        const size_t nUserS    = g_pack.loadSubtitlesTsvFile(userSubPath,    g_cfg.shapingMode, g_cfg.stripDiacritics);
        g_pack.finalize();
        avLog("Loaded TSV packs: labels=%zu (starter=%zu, user=%zu), subtitles=%zu (starter=%zu, user=%zu), arena=%zu B",
              g_pack.labelCount(), nStarterL, nUserL, g_pack.subtitleCount(), nStarterS, nUserS, g_pack.arenaBytes());
    }

    // 2. Pre-extract TrueType Arabic glyph outlines via Win32 GDI (ready for Phase-1 Scaleform font injection).
    std::wstring ttfPath = utf8ToWide(g_cfg.fontPath);
    if (!ttfPath.empty() && ttfPath.find(L':') == std::wstring::npos && ttfPath[0] != L'\\') {
        ttfPath = g_dataDir + ttfPath;
    }
    const std::wstring fontFam = utf8ToWide(g_cfg.fontName);
    if (g_glyphs.loadFromSystemOrFile(ttfPath, fontFam, font::ArabicGlyphTable::kDefaultEmSquare, true)) {
        avLog("GDI ArabicGlyphTable ready: family='%s', glyphs=%zu (%zu contours), EM=%d, asc=%.0f desc=%.0f",
              wideToUtf8(g_glyphs.resolvedFamily()).c_str(), g_glyphs.glyphCount(), g_glyphs.nonEmptyCount(),
              g_glyphs.emSquare(), static_cast<double>(g_glyphs.ascent()), static_cast<double>(g_glyphs.descent()));
        if (g_cfg.injectFonts) {
            if (g_fontBankCache.init(&g_glyphs)) {
                avLog("Scaleform ArabicFontBankCache ready (1.00x base bank prebuilt)");
            } else {
                avLog("WARNING: ArabicFontBankCache initialization failed; font injection inactive");
            }
        }
    } else {
        avLog("WARNING: GDI ArabicGlyphTable could not extract Arabic contours (family='%s')", g_cfg.fontName.c_str());
    }

    // 3. Wait tightly (10 ms poll) for Larp to map GTA VI 1.0.2.1 (before Scaleform initializes!).
    //    Throttle Pass-2 VirtualQuery walk to every 10th poll (100 ms); Pass-1 K32EnumProcessModules runs every poll.
    uint8_t* gameBase = nullptr;
    std::wstring modName;
    for (int i = 0; i < 60000 && !g_shuttingDown.load(std::memory_order_acquire); ++i) {
        const bool allowVqFallback = ((i % 10) == 0);
        gameBase = hooks::locateGameBase1021(&modName, allowVqFallback);
        if (gameBase) break;
        Sleep(10);
    }

    if (g_shuttingDown.load(std::memory_order_acquire)) {
        closeLogFile();
        return 0;
    }
    if (!gameBase) {
        avLog("Timed out waiting for GTA VI 1.0.2.1 image (SizeOfImage=0x%08X, TS=0x%08X); staying off.",
              kExpectedImageSize, kExpectedTimeStamp);
        closeLogFile();
        return 0;
    }

    // 4. Start lock-free background harvester if DumpUntranslated = 1 (module already pinned in DllMain).
    if (g_cfg.dumpUntranslated) {
        const std::wstring outLabels = g_dataDir + L"untranslated_labels.tsv";
        const std::wstring outSubs   = g_dataDir + L"untranslated_subtitles.tsv";
        if (g_harvester.start(outLabels, outSubs)) {
            avLog("AsyncHarvester active -> untranslated_labels.tsv%s",
                  g_cfg.translateSubtitles ? " & untranslated_subtitles.tsv" : " (subtitles require TranslateSubtitles=1)");
        }
    }

    if (g_shuttingDown.load(std::memory_order_acquire)) {
        g_harvester.stop(false);
        closeLogFile();
        return 0;
    }

    avLog("Located GTA VI 1.0.2.1 image @ %p (%s)", gameBase, wideToUtf8(modName).c_str());
    const std::wstring dumpAllPath      = g_dataDir + L"dumped_gxt2_all.tsv";
    const std::wstring dumpCompletePath = g_dataDir + L"dumped_gxt2_complete.tsv";
    const int hooked = hooks::installAll(gameBase, g_cfg, &g_pack,
                                         g_cfg.dumpUntranslated ? &g_harvester : nullptr,
                                         &avLog,
                                         (g_cfg.injectFonts && g_fontBankCache.isReady()) ? &g_fontBankCache : nullptr,
                                         g_cfg.dumpAllLoadedTables ? dumpAllPath.c_str() : nullptr,
                                         g_cfg.dumpAllGameTables ? dumpCompletePath.c_str() : nullptr);
    avLog("Ready: %d hook(s) active.", hooked);
    return 0;
}

}  // namespace
}  // namespace av

extern "C" __declspec(dllexport) BOOL WINAPI ArabicVice_WaitReady(DWORD timeoutMs) {
    HANDLE ev = av::g_readyEvent.load(std::memory_order_acquire);
    if (!ev) return TRUE;
    return (WaitForSingleObject(ev, timeoutMs) == WAIT_OBJECT_0) ? TRUE : FALSE;
}

BOOL APIENTRY DllMain(HMODULE hModule, DWORD reason, LPVOID reserved) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(hModule);
        av::g_self = hModule;
        // Create manual-reset readiness event BEFORE spawning bootWatcherThread so ArabicVice_WaitReady
        // deterministically synchronizes host startup with zero async boot race.
        HANDLE ev = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        av::g_readyEvent.store(ev, std::memory_order_release);

        // Pin ArabicVice.dll permanently BEFORE spawning bootWatcherThread (fail-closed: if pinning
        // fails, do not spawn any background thread or install hooks).
        bool spawned = false;
        HMODULE pinned = nullptr;
        if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                               reinterpret_cast<LPCWSTR>(&DllMain), &pinned) && pinned) {
            if (HANDLE th = CreateThread(nullptr, 0, av::bootWatcherThread, nullptr, 0, nullptr)) {
                CloseHandle(th);
                spawned = true;
            }
        }
        if (!spawned) {
            av::signalReadyEvent();
        }
    } else if (reason == DLL_PROCESS_DETACH) {
        if (reserved != nullptr) return TRUE;  // Process exit: never touch locks/threads
        av::g_shuttingDown.store(true, std::memory_order_release);
        av::signalReadyEvent();
        av::hooks::shutdownAll(true);
        av::g_harvester.stop(true);
    }
    return TRUE;
}
