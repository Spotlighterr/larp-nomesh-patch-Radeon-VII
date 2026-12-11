# AMD Radeon VII (Vega 20 / GCN 5) Crash Report & Codex Fix Brief

## Target Repository / Branch
- Upstream: `cgz12345/larp-nomesh-patch`
- Tested builds:
  - `v0.7.0` (`larp-nomesh-v0.7.0-win64.zip`)
  - `v0.7.1-test` from branch `v071-crash-fixes` (commit `d8af93d`, GitHub Actions run `48860626570`)
- Related upstream issue: `cgz12345/larp-nomesh-patch#36`

## Host System
- **GPU:** AMD Radeon VII (16 GB HBM2, Vega 20 / GCN 5, PCI vendor `0x1002`)
- **Driver:** `31.0.23013.14001` (2025-02-25, Adrenalin Polaris/Vega maintenance branch, Vulkan `1.3.264` / `25.3.1`)
- **CPU:** AMD Ryzen 5 5600 (6C/12T)
- **RAM:** 16 GB (33 GB commit limit with SSD pagefile)
- **OS:** Windows 11 Pro for Workstations 24H2 (Build 26100)
- **Title:** Xbox Series build `1.0.2.1` (`7952987A`, `--console series-s`)

## GPU Capabilities Reported on Windows D3D12
- `D3D12_OPTIONS12.EnhancedBarriersSupported = false` (uses experimental **legacy D3D12 barrier fallback**)
- `WaveLaneCountMin = 64, Max = 64` (Wave64-only; logical Wave32 partitioning active)
- `MeshShaderTier = 0` (`mesh_emulation=true`)
- `BarycentricsSupported = false` (`no_barycentrics=true`)
- `RaytracingTier = 0.0` (`LARP_ALLOW_NO_RT=1`, `LARP_RT_MISS=1`)
- `ID3D12Device15 / D3D12_OPTIONS22` byte-offset buffer views: `supported=false`
- `TiledResourcesTier = 3`

## What Works
- Host D3D12 device initializes cleanly via the legacy barrier fallback.
- SwapChain (`1920x1080`, format `28`, tearing `true`) and FSR `3.1.6` initialize cleanly.
- Game boots, compiles initial pipelines, and presents ~123 frames (~24.6 FPS) during startup/loading.

## Exact Failure (Reproducible 100% on both `v0.7.0` and `v0.7.1-test`)
~6–7 seconds after launch, immediately after sparse/tiled resource initialization, `larp.exe` exits with `-2005270523` (`0x887A0005` / host GPU failure) due to `ID3D12GraphicsCommandList::Close()` returning `E_INVALIDARG (0x80070057)`:

```text
WARN larp_gpu::heapfeed: the title's graphics heap ... is not fed, its buffers have host copies of their own: legacy resource states cannot represent all overlapping accesses of the shared fed heap
INFO larp_gpu::fsr: FSR: the title's upscaler context made ... max_render=960x544 max_upscale=1920x1080 headers="4.1.1" runs="3.1.6"
INFO larp_gpu::sparse: tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, mapped where they are used; the buffers of streamed geometry too from tier 2 tier=3
ERROR larp_gpu::host: a host command list did not close (The parameter is incorrect. (0x80070057)): a command recorded into it was invalid (list=1191, mesh_used=false, mesh_flushes=0, mesh_batch=true, mesh_compact=false)
```

### Ruled-out Factors
- Setting `LARP_MESH_EMU_BATCH=0`, `LARP_SKIP_SHADOW_MESH=1`, `LARP_NO_LIVE_QUADS=all` still hits the exact same `Close() -> E_INVALIDARG (0x80070057)` with `mesh_used=false, mesh_flushes=0, mesh_batch=false`.
- Using `vkd3d-proton 2.14.1` + `DXVK 2.6.1` provides Enhanced Barriers and creates the SwapChain, but crashes inside AMD's Windows Vulkan driver (`amdvlk64.dll` -> `amdxc64.dll+0x8e811`, `0xc0000005`) even with `VK_LOADER_LAYERS_DISABLE=~implicit~` and `VKD3D_DISABLE_EXTENSIONS=VK_EXT_descriptor_buffer`.
- `LARP_D3D12_DEBUG=1` could not capture D3D12 validation text yet because Windows `Graphics Tools` (`d3d12SDKLayers.dll`) was not installed on the test machine.

## Goal for Codex
Investigate and fix the `ID3D12GraphicsCommandList::Close() -> E_INVALIDARG (0x80070057)` failure on the **legacy D3D12 barrier path** (`EnhancedBarriersSupported == false`, Wave64-only, `mesh_used=false`) on branch `v071-crash-fixes`:
1. Audit all legacy `ResourceBarrier` (`D3D12_RESOURCE_BARRIER`) translation/emission paths in `larp_gpu` for invalid transitions that D3D12 rejects at `Close()` (e.g., invalid `StateBefore == StateAfter`, incompatible read/write state combinations, `COMMON` vs `GENERIC_READ` / `COPY_DEST` / `UNORDERED_ACCESS` mismatches, subresource index out of range, or transitions on reserved/tiled/upload/readback heaps).
2. Audit interactions between the non-fed graphics heap (`heapfeed` legacy fallback), `sparse` tiled resources (`UpdateTileMappings` / reserved buffers), and legacy resource state tracking around early loading command lists (`list ~1190-1265`, `mesh_used=false`).
3. Add defensive validation / logging of the exact failing barrier or command right before `Close()` when legacy barriers are active so any remaining invalid state transition is immediately surfaced even without Windows Graphics Tools installed.
