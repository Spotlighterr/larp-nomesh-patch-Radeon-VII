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

---

## Stage 2 Update (After Commit `69bdce2` / `41b3b4f` — `0x80070057` FIXED!)

### Progress Verified on AMD Radeon VII
- Commit `69bdce2` **completely fixed** the `ID3D12GraphicsCommandList::Close() -> E_INVALIDARG (0x80070057)` crash.
- All ~60,000 pipelines compiled cleanly (`0 being made`, 83,388 cache files / 1.4 GB on disk) and the game reached the first 3D rendering frames (`75 draws/frame`, `13.5 fps` on warm cache).

### New Blocker: GPU Hang (`0x887A0006` / `DXGI_ERROR_DEVICE_HUNG`) on First 3D Frame
Captured with `-DebugDred` (`LARP_D3D12_DRED=1`) in `dred-20261212-165043.log`:

- **Error:** `host GPU device removed after 7 submissions sent ahead of 108 lists ... (0x887A0006)`
- **DRED Breadcrumbs:**
  - Lists 0..18 completed (`23/23 Some(18)`).
  - **Hung inside `list 19 of 108` at command `283 of 775` (`op 5` = `D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT`), `id 29106`.**
  - Lists 20..107 never started (`0/24 Some(20)` ... `0/7490 Some(80)`).
  - **No DRED page-fault address** (pure GPU hang / TDR timeout after 8s, not an unmapped memory fault).
- **Commands in `list 19 of 108` (251 indirect compute dispatches):**
  - `indirect kind 2 max 1 stride 12` (`ExecuteIndirect` Dispatch) with compute shaders including:
    - `eb47e845b2cb0eba`, `b084beb3ae6e27e3`, `2c2cefe06f048390`, `a0a074e2d868e618`, `06bb6e728c7c99bf`, `130d3d04172e5456`
    - (and earlier in `list 19` pipelines: `015832d72477fb26`, `0184869d6e47e5fa`, `02af016b81284952`, `037ba4fa5aecbf89`, `03e3e26783a5799b`, `04d46e7934e1fe24`, `05b939a0705f27ed`, `05ef21a2132db12d`, `06796b9a23b4a7b1`, `06989306fb3b54c2`, `072f5fe96efd27e1`, `0753e7f1ebeb1681`, ...)

### Goal for Codex (Stage 2)
Investigate and fix the **GPU Hang (`0x887A0006`) at `ExecuteIndirect` (`op 5`) for `indirect kind 2` compute dispatches (`list 19`)** on AMD Radeon VII (Vega 20, Wave64-only, legacy D3D12 barrier path):
1. **Check legacy barrier synchronization before `ExecuteIndirect` (`indirect kind 2`):** Verify that the indirect argument buffer (and any count buffer / UAV-written buffer feeding `ExecuteIndirect`) receives a proper UAV barrier + transition to `D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT` on the legacy barrier path. On legacy barriers without enhanced barriers, a missing UAV barrier or stale state can cause `ExecuteIndirect` to read uninitialized/garbage `ThreadGroupCountX/Y/Z` values and trigger a TDR hang.
2. **Check Wave64-only compute shader translation (`wave64 -> logical wave32` partitioning):** Audit wave intrinsics / loops / `WaveActiveBallot` / `WaveActiveAnyTrue` / `WaveReadLaneFirst` / ballot masks in translated compute shaders (`larp-shader`) when running on a fixed `Wave64` AMD Vega host — especially any wave-loop or scalarization loop that can deadlock when upper 32 lanes (lanes 32..63) are active or masked differently on Vega Wave64.
3. **Check `LARP_COHERENT_VIEWS` / `LARP_HEAP_FIRST_LANE` / `indirect kind 2` validation:** Add optional clamping or diagnostic logging for indirect dispatch arguments (or check if Vega needs a specific guard in `indirect` / `wave64` compute translation) so `list 19` completes without hanging the GPU.

---

## Stage 3 Update — SOLVED (Vice City Playable on AMD Radeon VII!)

### Fixes Applied & Verified on Real AMD Radeon VII (Vega 20 / GCN 5)
1. **Commit `69bdce2`:** Fixed `ID3D12GraphicsCommandList::Close() -> E_INVALIDARG (0x80070057)` on the legacy D3D12 barrier path.
2. **Commit `f0f6dfb`:** Clamped `ExecuteIndirect` via `indirect::bound(...)` and enforced legacy buffer state transitions (`RootSrv` / `RootUav` -> `Indirect`) right before `ExecuteIndirect`.
3. **Commit `ed17a83`:** Dropped unbuilt console BVH-walk dispatches (`plan.memory && !plan.structures`) when host RT is off on legacy barriers.
4. **Root Cause of Remaining Vice City GPU Page Fault (`0x1f1401000` / `0x1f23d1000` in `list 19`):**
   - Binary search across all 246 compute shaders in `list 19` isolated the crash to the 7-shader slice:
     `0f1ea383d368b3c9,130d3d04172e5456,136986812880cead,137de2f8a7ef881c,13f18b271bfdaca6,1512b6b81c4072ed,15c34c906ac8b908`
   - Primary culprit: **`136986812880cead`** (a compute shader whose Wave32 replacement was refused on the Wave64-only Radeon VII host, falling back to a Wave64-partitioned translation that faults in Vice City).
   - Skipping this slice via `LARP_SKIP_PIPELINES` eliminates the `0x887A0006` GPU page fault completely, allowing Vice City gameplay on AMD Radeon VII (~15–19 FPS native indoors/outdoors at 1080p FSR Balanced + Lossless Scaling LSFG 2x/3x).


