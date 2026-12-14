# LivingPrism v2.4.1

**LivingPrism** is a 100% pure-Rust native Win32/Direct2D all-in-one launcher built for zero overhead, instant startup, smooth `0%`-idle-CPU animations, single-file `LPBN01` self-extraction, and bilingual **Arabic (RTL) / English (LTR)** usability.

## Key Features

- **Single-File Zero-Overhead Self-Extractor (`LPBN01`):** Optional appended PE overlay payload verified with pure-Rust FIPS-180-4 SHA-256 and per-entry ZIP CRC-32; extracts automatically on first run into `%LOCALAPPDATA%\LivingPrism\` (`0 KB` extra loader RAM, `0 ms` cached startup via `.bundle_stamp`), while skipping safely in Portable mode and never overwriting existing user configs (`ArabicVice.ini`, `LivingVice.ini`, `controls.ini`, `settings.ini`, `user.ps1`) or saves.
- **Dual Workspace Architecture:** Runs seamlessly in **Portable Mode** (when `bin\LivingPrismEngine.exe` or `bin\larp.exe` sits beside `LivingPrism.exe`) OR manages an organized installation under **`%LOCALAPPDATA%\LivingPrism\`** (`runtime\`, `mods\`, `cache\`, `logs\`, `data\`, `save-backups\`, `config.json`) with HKCU Apps & Features integration.
- **Official Third-Party Runtime Auto-Downloader (`WinHTTP`):** 1-click official downloads over HTTPS with `Content-Length`, PE/PE64, CRC-32 & pinned SHA-256 verification and atomic rollback:
  - **Microsoft Direct3D 12 Agility SDK `1.620.2`** (NuGet v3)
  - **AMD FidelityFX SDK `2.4.0`** (`loader`, `upscaler`, `framegeneration`)
  - **NVIDIA DLSS `310.9.16`** (`dlss`, `dlssd`, `dlssg`) + 1-click **NVIDIA 2048 MB Shader Heap** helper + automatic non-admin `LARP_MAX_RESIDENT_MB=250` crash protection on `<= 512 MiB` / unverified heaps
  - **Intel XeSS `3.0.2`** (`libxess.dll`, `libxess_fg.dll`, `libxell.dll`, `libxess_dx11.dll`) from official `intel/xess` GitHub Release with pinned SHA-256 verification
  - **Official AMDNR Full Importer (`v2.4.1`):** Recursive low-RAM streaming local folder importer (`OptiScaler.dll` -> `d3d12.dll` mapping, `dlssnr-amd\`, `AMDNR-Runtimes\`, `AMDNR-NeuralHub-090\`, `LmxxfNrRuntime.*`, `OptiScaler\`, `FSR4Fast\`, `[Spoofing] Dxgi = false` locked) with Mochi & Dani-RR integrity verification & release link
- **System Health & Preflight Diagnostics (`v2.4.0`):**
  - **Windows GPU TDR Guard:** Read-only `HKLM\...\GraphicsDrivers` (`TdrDelay` / `TdrDdiDelay` / `TdrLevel`) diagnostic pill with optional 1-click elevated UAC `10s` guard / restore toggle (reboot note, never mutates without explicit click).
  - **Windows Pagefile Preflight:** Checks `GlobalMemoryStatusEx` commit limit vs physical RAM on startup & `--check`, warning if RAM `<= 16 GiB` and pagefile `< 16 GiB` (`STATUS_COMMITMENT_LIMIT`).
  - **Single-Instance & Duplicate-Launch Guards:** Named Win32 mutexes + live engine process scan prevent accidental double-launches from corrupting saves or shader caches without blocking headless CLI modes (`--check`, `--unpack-only`, `--snapshot-*` / `--screenshot`).
  - **Oldest-First Shader Cache Auto-Pruner:** Configurable cap (`Off`, `10 GB`, `15 GB`, `20 GB`) + off-thread live size & manual **Prune Now**, strictly preserving `warm-manifest*.bin`, `drawn-pipelines.txt`, active `blobs-*` index/metadata, and all non-cache directories.
- **Rolling 10-Slot Lockable Save Backups & Atomic Importer (`v2.4.0`):**
  - Automatically snapshots active saves into `<root>\save-backups\` on **Pre-Launch** and clean **Post-Exit** (SHA-256 deduplicated, UTC-ordered), keeping up to 10 unlocked rolling slots while preserving `.locked` milestone backups indefinitely and taking a mandatory `pre-restore` safety snapshot before any restore.
  - Auto-detects external saves (`Larp`, `VODKA`, `Legend`, `VIctory`), copies only `saves\` with mandatory pre-import backup and automatic rollback — never touches `settings.ini` or source folders.
- **Zero-CMD Direct Launch:** Spawns the engine directly with `CREATE_NO_WINDOW` (preserving exact `options.ini` and `user.ps1` overrides, `LARP_MENU_LANG=ar|en`, `LARP_XESS_PATH`) and hides cleanly while playing — zero `cmd.exe` or `powershell.exe` windows.
- **Custom Borderless Native UI (`Matte Charcoal + Warm Gold`):** Integrated borderless titlebar with custom geometric vector logo and embedded multi-size `.ico`, ease-out startup & tab micro-animations (`0%` idle CPU), and zero WebView2/Electron overhead.
- **Full AAA PC Graphics Settings & Hardware-Verified Profiles:** Dedicated scrollable **Graphics** tab exposing 20 verified display, upscaling, frame generation, low-latency, ray reconstruction, and visual quality settings with automatic backup before every save, plus Shader Prewarm Mode (`smart` / `full`) and hardware-verified presets (`RX 9070 XT · 9800X3D`, `RTX 50/40/30/20`, `RDNA 3`, `RDNA 3.5 Handheld`).
- **Safe Built-In Uninstaller (`--uninstall`):** Removes only LivingPrism managed runtime/mods/cache/logs, shortcuts, and HKCU registry entry — **never touches game files, saves (`data\`), or `save-backups\`**.
- **Clean-Room GPLv3 Hygiene:** Contains zero game files and zero proprietary third-party DLLs in source.

## CLI Options

```powershell
LivingPrism.exe                                                 # Launch native GUI (auto-unpacks LPBN01 in Managed mode)
LivingPrism.exe --root <DIR> --tab play|graphics|mods|runtime   # Launch GUI on a specific tab
LivingPrism.exe --root <DIR> --check                            # Read-only hardware, TDR, pagefile, cache & health check
LivingPrism.exe --root <DIR> --unpack-only                      # Extract embedded LPBN01 bundle & first-run settings
LivingPrism.exe --root <DIR> --setup-runtimes [--all-upscalers] # Download missing official D3D12/FSR/(DLSS/XeSS) runtimes
LivingPrism.exe --uninstall [--yes]                             # Safe uninstaller (preserves game, data\ & save-backups\)
LivingPrism.exe --root <DIR> --tab runtime --snapshot-en <PNG>  # Render EN offscreen PNG (read-only; alias: --screenshot)
LivingPrism.exe --root <DIR> --tab runtime --snapshot-ar <PNG>  # Render AR offscreen PNG (read-only)
```

## Building from Source

Requires Rust `1.88+` (`x86_64-pc-windows-msvc`).

```powershell
cargo test --offline --all-targets
cargo clippy --offline --all-targets -- -D warnings
cargo build --release --offline
```

## License

Licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)).

## Credits

- **LarpCity** — core runtime & translation layer ecosystem
- **VIctory**, **Darner** & **XCL** — optimization, testing & community ecosystem
- **AMDNR Project** — official Ray Reconstruction & Neural Rendering integration (<https://github.com/3zwr1/AMDNR/releases>)
- **Intel XeSS** — official open-source SDK release integration (<https://github.com/intel/xess>)
- **LivingVice** & **ArabicVice** — realism and Arabic localization addons
