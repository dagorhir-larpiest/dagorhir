# Dagorhir Zen 5 RTX-50 Series 60 FPS Experimental v0.1

An experimental Windows build focused on smooth 60 FPS gameplay and high 0.1% lows.

**No game files or assets are included.** Only use with legally purchased games. Not affiliated with any third party.

## Benchmark

- Tested at 4K DLSS 4 Quality (no frame generation, 60 FPS cap, Ryzen 7 9800X3D + RTX 5090 400 W): **59.90 FPS average**, **50.36 FPS 1% low**, **43.56 FPS 0.1% low** (**27.0 ms** worst single frame on a full-map 250 m/s flyover, all screenshots visually clean).

## Supported CPUs and GPUs (Which Build to Pick)

### Zen 5 Build (`Dagorhir-Zen5-RTX50-60FPS-Experimental-v0.1-Zen5`)
Use this build **only** if your CPU is **AMD Zen 5**:
- **Desktop:** AMD Ryzen 9000 series (9600X, 9700X, 9800X3D, 9900X, 9900X3D, 9950X, 9950X3D).
- **Laptop / Mobile:** AMD Ryzen AI 300 series (Strix Point / Strix Halo) and Ryzen 9000HX series (Fire Range).
- Do not use the Zen 5 build on Intel or older AMD CPUs. It uses Zen 5 instructions and will crash on non-Zen-5 CPUs.

### Universal Build (`Dagorhir-Zen5-RTX50-60FPS-Experimental-v0.1-Universal`)
Use this build for everything else:
- **All Intel CPUs:** Intel Core 4th through 14th Gen, and Core Ultra 100 / 200 series.
- **AMD Ryzen 1000 / 2000 / 3000 / 5000 / 7000 series:** Zen 1 through Zen 4.

### Supported GPUs
- **Primary target:** NVIDIA GeForce RTX 50 Series (RTX 5090, 5080, 5070 Ti, 5070).
- **Also compatible with:** NVIDIA RTX 20 / 30 / 40 Series, AMD Radeon RX 6000 / 7000 / 9000 Series, and Intel Arc (DLSS automatically falls back to FSR on non-NVIDIA GPUs).

## How to Install and Run

1. Extract the release zip for your CPU into any folder (for example, `C:\Dagorhir\`). Keep `larp.exe`, `SDL3.dll`, and the `shader-replace` folder together in that folder.
2. If you already have an existing `larp` setup with `D3D12`, `dlss`, or `fsr` folders, either copy those folders next to `larp.exe`, or extract this zip directly into that existing folder to replace the old files.
3. Launch from PowerShell or Command Prompt (no environment variables required):

```powershell
.\larp.exe run "C:\path\to\game_scarlett_master.exe" --execute
```

On first launch with an empty shader cache, shaders compile once before gameplay starts (a few minutes depending on your CPU). Subsequent launches load from cache in seconds.

Press **F10** in game to open the settings menu.

## Building from Source

Requirements: Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), Visual Studio 2022 C++ Build Tools, and Windows 10/11 SDK (`dxc.exe`).

```powershell
cargo build --release -p larp
```

Outputs `target\release\larp.exe` and `target\shader-replace\`. The default `.cargo/config.toml` targets `x86-64-v3` (Universal); set `RUSTFLAGS="-C target-cpu=znver5"` for the Zen 5 build.

## License

- **Combined work and new modifications in this build:** Licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)**, see [LICENSE-AGPL-3.0](LICENSE-AGPL-3.0).
- **Upstream files:** All unmodified upstream source files from `VIctory`, original `CNF larp`, `larpcity/larp`, `Darner`, `gimzzylarp`, `OceanDrive`, `larp-amd`, and other upstream projects remain under their original **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** license and copyright notices, see [LICENSE](LICENSE).
- **GPLv3 / AGPLv3 combination:** Combining `GPL-3.0-or-later` upstream code with `AGPL-3.0-or-later` modifications is explicitly permitted under Section 13 of the GNU GPLv3. Under Section 13, GPLv3 continues to apply to the GPLv3-covered portions, while the combined work as a whole is governed by AGPLv3.
- **Bundled permissive components:** Retain their own licenses (`crates/larp-gpu/d3d12ma/LICENSE.txt`, `crates/larp-gpu/d3d12ma/NOTICES.txt`, `crates/larp-gpu/src/nis/LICENSE.txt`, and crate licenses in `Cargo.lock`). External runtime DLLs (`D3D12Core.dll`, NVIDIA Streamline/DLSS/Reflex, AMD FidelityFX, `SDL3.dll`, MFG Unlocker) are separate third-party software under their own licenses.

## Acknowledgments

This project builds on the work of many upstream projects and contributors:

### Direct Upstream Lineage
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and contributors (`GPL-3.0-or-later`) - foundational loader, runtime services, D3D12 backend, and shader recompiler.
- **Original CNF `larp` (`1c2a608`, `GPL-3.0-or-later`)** by CNF (Oryx89 and contributors) - the original `larp` base fork of VIctory.
- **[larpcity/larp](https://github.com/larpcity/larp)** (and `gamingwithhomie/larp`, `GPL-3.0-or-later`) and all its maintainers and PR contributors - upstream `v1.2.2` through `v1.2.6-rc.2` base, fixes, and documentation.
- **GIMZZY (`gimzzylarp` 3.0 / 4.0 / 4.04, `GPL-3.0-or-later`)** - audio, water, Streamline/MFG, KBM/UI, and SIMD/BCPack work.
- **[Ocean Drive](https://oceanport.site/SpaYco/OceanDrive)** by SpaYco (`GPL-3.0-or-later`).
- **[larp-amd](https://github.com/iceboerg00/larp-amd)** by iceboerg00 (`GPL-3.0-or-later`) and contributors (including Bov3rs, Dyll-Dot, and MrEikka/jaxe) - AMD RDNA 2/3/4 stability and shader fixes.
- **[Darner](https://github.com/tyr0nsur/Darner)** / **[TrustNo1/Darner](https://git.gtahub.st/TrustNo1/Darner)** (`GPL-3.0-or-later`) - mouse/keyboard bindings, 1:1 mouse camera, map/menu hooks, DualSense HID (with marquezini), button prompts, `nv-profile`, HDR10, theme, and Z-ROX controller hold (Zettrox).
- **[XCL](https://github.com/ivall/xcl)** by ivall and contributors (`GPL-2.0-only`) - behavioral reference only; no GPL-2.0-only code is included in this repository.

### Upstream Forks, Projects, and Research Credited by Upstream
- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by readmet3xt-lab and contributors.
- **VIctory community forks:** [fxceless/victory-fork](https://github.com/fxceless/victory-fork), [avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX), [codec-d/cool_fox](https://github.com/codec-d/cool_fox), [DexNom/VIctory](https://github.com/DexNom/VIctory), [Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD), [trustno1-coder/VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA), [advantyx/VIctyx](https://github.com/advantyx/VIctyx), [FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY), [myokex/victory-amd](https://github.com/myokex/victory-amd), and CuteBooty/victory-8gb.
- **Performance, streaming, and format research:** [lobomfz/VIctory-xmem](https://github.com/lobomfz/VIctory-xmem) (lobomfz, lucalocastro), [crbns/victory-tapin](https://github.com/crbns/victory-tapin), [holdmysocks/SixNG](https://github.com/holdmysocks/SixNG) (RDS5/ETPF texture-store research), and Mitto (`drawn-pipelines.txt` hot-PSO residency design).
- **Community forks and patches:** [sov87/larp-weather-fix](https://github.com/sov87/larp-weather-fix) (weather fix), `larp-dilih` (RicerBoy / DropItLikeItsHot, console instruction patching), DelusionFix (DelusionalWizard), SAS CNF launcher (SASKOMANDO), `VIda-LARP` (Zelbrad), and [MrStuffnStuff/larp-amd-linux](https://github.com/MrStuffnStuff/larp-amd-linux) / `larp-amd-linux` (StormicK).
- **Third-party source and runtime components:** FFmpeg (`wmaprodec.c` and `wmaprodata.h`, `LGPL-2.1-or-later` used under `GPL-3.0-or-later`), AMD D3D12 Memory Allocator (`MIT`), NVIDIA Image Scaling (`MIT`), Mesa / Valve Corporation and AMD `addrlib` (`MIT`), Xbox2Windows (`MIT`), `iced_x86` (`MIT`), SDL3 (`zlib`), Microsoft D3D12 Agility SDK, NVIDIA Streamline/DLSS/Reflex, AMD FidelityFX SDK, and MFG Unlocker by dashdogy (`MIT` / Intel XeSS terms).
