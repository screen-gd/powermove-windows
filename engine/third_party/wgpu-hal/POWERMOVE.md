# Vendored wgpu-hal 30.0.1

Upstream: crates.io `wgpu-hal` 30.0.1 (git `40f4a34ebaf56f9a046231f54125ad046239d3f3`,
`wgpu-hal/`), MIT OR Apache-2.0 (`LICENSE.MIT`, `LICENSE.APACHE`). The crate is
patched in through `[patch.crates-io]` in both `engine/Cargo.toml` and
`apps/native/Cargo.toml`; each workspace's `Cargo.lock` then lists `wgpu-hal`
30.0.1 without a registry source or checksum.

The only Powermove change is a persistent Direct3D 12 shader-bytecode cache in
`src/dx12/device.rs`, with small support changes in `src/dx12/mod.rs` and
`src/dx12/shader_compilation.rs`.

Why: pm-studio's path tracer lowers to hundreds of KiB of HLSL. DXC spends
minutes compiling it, and wgpu's upstream shader cache is per device, so a
process that created a renderer per test compiled the same kernel again and
again. The persistent cache stores compiled bytecode for HLSL sources of at
least 64 KiB. Cache keys cover the generated HLSL, entry point, stage, shader
model, naga options, compiler kind, device features, whether shader debug
information is enabled, and the debug-info workaround. Files live under
`%PM_ENGINE_CACHE%\dx12-shader-cache-v1` (or
`%LOCALAPPDATA%\powermove-engine\dx12-shader-cache-v1`); set
`WGPU_DX12_SHADER_CACHE_DIR` to override the directory.

To update wgpu-hal, copy the new crates.io release here, reapply the marked
persistent-cache block in `load_shader`, and refresh both lockfiles
(`engine/Cargo.lock` and `apps/native/Cargo.lock`).
