# Credits & Attribution

**LivingPrism** is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**.

## Upstream Code
- **`larp` (`larpcity/larp`)** — Upstream `GPL-3.0-or-later` Xbox Series X|S D3D12/DXIL compatibility layer. `engine/` is a direct fork of `larp`, and all upstream authors and license headers are preserved in `engine/`.

## External Tooling & Optional Third-Party Runtimes (Not Bundled)
None of the following proprietary binaries are committed to this repository or bundled in release archives:
- **Microsoft DirectX 12 Agility SDK & DirectXShaderCompiler (`DXC` / `dxil.dll`)** — Shader compilation, DXIL validation, and D3D12 runtime.
- **AMD FidelityFX SDK** — Optional FSR / Frame Generation libraries (user-initiated download from official vendor endpoints or manual placement in `bin/`).
- **NVIDIA Streamline / DLSS SDK** — Optional DLSS libraries (user-initiated download from official vendor endpoints or manual placement in `bin/`).
- **Intel XeSS SDK** — Optional XeSS libraries (user-initiated download from official Intel GitHub Releases or manual placement in `bin/`).
- **OptiScaler & AMDNR** — Independent external community projects supported as optional user-installed compatibility layers.
- **Rust, CMake, and MSVC / Windows SDK** — Build toolchains for `engine/`, `launcher/`, and `arabic-vice/`.

## Attribution Corrections
If any upstream file, license notice, or attribution is inaccurate or missing, please open a GitHub issue so we can correct it promptly.
