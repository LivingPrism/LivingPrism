# Credits & Attribution — LivingPrism

**LivingPrism** is a 100% open-source project licensed under **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. We deeply appreciate and formally credit every upstream project, engineer, and open-source community whose research and code made modern PC compatibility layers and upscaling pipelines possible:

## Upstream Compatibility & Shader Research
- **`larp` (`larpcity/larp`) & Upstream Contributors** — Foundational Xbox Series X|S D3D12/DXIL compatibility layer architecture, shader compiler, and replacement shader work (`GPL-3.0-or-later`).
- **Community Fork & Research Contributors** — Including performance, GPU stability, write-watch, and shader-compiler work shared publicly across open-source `GPL-3.0` repositories such as **`vodka`**, **`jaxe`**, **`MiniXS`**, **`Boxon`** (64-way striped write-watch & 4 KiB dirty-page tracking), **`DropItLikeItsHot`**, **`wizardslop`**, and community shader/RT contributors (including `sott` and upstream PR authors).

## Upscaling, Ray Reconstruction & Denoising Ecosystem
- **AMDNR (AMD Neural Denoiser / Ray Reconstruction community project)** — Special thanks to the AMDNR project and its contributors for advancing Neural Denoising & Ray Reconstruction support on AMD Radeon GPUs. LivingPrism bundles zero proprietary AMDNR binaries and provides clean compatibility & folder-import support for users who install official AMDNR themselves.
- **OptiScaler** — Open-source upscaler & frame-generation middleware community.
- **AMD FidelityFX SDK** — Official FidelityFX Super Resolution (FSR 3 / FSR 4) & Frame Generation libraries (downloaded from official AMD endpoints at user request).
- **NVIDIA Streamline / DLSS SDK** — Official DLSS Super Resolution, Ray Reconstruction, and Frame Generation libraries (downloaded from official NVIDIA endpoints at user request).
- **Intel XeSS SDK** — Official Intel XeSS / XeFG / XeLL libraries (downloaded from official Intel GitHub Releases at user request).

## Tooling & Core Open-Source Libraries
- **Rust Language & Crate Ecosystem** — Powers the LivingPrism engine, portable native `LivingPrism.exe` launcher, and `ArabicVice` localization tooling.
- **Microsoft DirectXShaderCompiler (`DXC`), `dxil.dll`, & Direct3D 12 Agility SDK** — HLSL/DXIL compilation, validation, and official D3D12 runtime tooling.
- **Arabic & Multilingual Localization Community** — Testing and linguistic review for full right-to-left Arabic (`العربية`) and multilingual localization (`ArabicVice`).

---

## License & Compliance
All LivingPrism original code and modifications to GPL-licensed components are released publicly in full compliance with **`GPL-3.0-or-later`**. Third-party SDK runtimes remain the property of their respective owners and are never redistributed inside this repository.

If you believe an attribution is missing or needs correction, please reach out in our Discord ([discord.gg/F67gXefeCt](https://discord.gg/F67gXefeCt)) or open an issue directly on GitHub.
