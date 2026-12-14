# Security & Verification Policy — LivingPrism

## Transparent Plain-Archive Releases
- Official releases are built publicly by GitHub Actions (`.github/workflows/ci-release.yml`) from tagged commits and distributed as a **plain, inspectable `.zip` archive** (`LivingPrism-<tag>-win64.zip`) with per-file `SHA256SUMS.txt`.
- No self-extracting `.exe` wrappers, obfuscation, or runtime packers are used in official releases.
- Users who prefer to avoid any network download in the launcher can skip `Setup Runtimes`, place vendor SDK DLLs into `bin/` manually, or run `bin\LivingPrismEngine.exe` directly.
- You can verify every binary by comparing `SHA256SUMS.txt` against the GitHub Actions run log or compiling locally from source.

## Zero-Piracy Policy
- **LivingPrism** contains zero copyrighted game files, game binaries, encryption keys, ISOs, or saves.
- Any issue, pull request, or Discord message requesting or sharing pirated files will be removed immediately.

## Reporting Vulnerabilities
If you find a security vulnerability or memory-safety bug in `launcher/`, `engine/`, or `arabic-vice/`, please open a private security advisory on GitHub or report it responsibly via [GitHub Issues](https://github.com/LivingPrism/LivingPrism/issues).
