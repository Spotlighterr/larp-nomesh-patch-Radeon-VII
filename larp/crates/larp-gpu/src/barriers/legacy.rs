use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UINT;

use super::{Global, Texture, LAYOUT_UNDEFINED};
use crate::askwhy::Who;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn enable() {
    ENABLED.store(true, Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

pub(crate) fn state(layout: u32, flags: u32) -> D3D12_RESOURCE_STATES {
    let read = 0xc0 | 0x800;
    let depth = if flags & 2 != 0 { 0x20 } else { 0 };
    let bits = match layout {
        0 | 18 | 24 | 30 | 31 | LAYOUT_UNDEFINED => 0,
        1 | 19 | 25 => read | depth,
        2 => 0x4,
        3 | 20 | 26 => 0x8,
        4 => 0x10,
        5 => 0x20,
        6 | 21 | 27 => read,
        7 | 22 | 28 => 0x800,
        8 | 23 | 29 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        11 => 0x100_0000,
        _ => crate::host::fail(format_args!("legacy barriers: unsupported texture layout {layout}")),
    };
    D3D12_RESOURCE_STATES(crate::host::legal_for(flags, bits) as i32)
}

pub(crate) fn state_for_desc(layout: u32, desc: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_STATES {
    sanitize_state_for_desc(state(layout, desc.Flags.0 as u32), desc)
}

fn valid_shading_rate_image(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == DXGI_FORMAT_R8_UINT
        && desc.MipLevels == 1
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.SampleDesc.Quality == 0
        && desc.Layout == D3D12_TEXTURE_LAYOUT_UNKNOWN
        && (desc.Flags.0 & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) == 0)
}

pub(crate) fn sanitize_state_for_desc(state: D3D12_RESOURCE_STATES, desc: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_STATES {
    let bits = state.0 as u32;
    if (bits & 0x2000 != 0 && desc.SampleDesc.Count <= 1)
        || (bits & 0x1000 != 0 && desc.SampleDesc.Count != 1)
        || (bits & 0x100_0000 != 0 && !valid_shading_rate_image(desc)) {
        D3D12_RESOURCE_STATE_COMMON
    } else { state }
}

fn warn_invalid(reason: &'static str, barrier: &D3D12_RESOURCE_BARRIER) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    if SEEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).insert(reason) {
        let details = unsafe { match barrier.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                let t = &*barrier.Anonymous.Transition;
                let desc = t.pResource.as_ref().map(|r| r.GetDesc());
                format!("resource={:p} subresource={} before={:#x} after={:#x} desc={desc:?}",
                    t.pResource.as_ref().map_or(std::ptr::null_mut(), |r| r.as_raw()),
                    t.Subresource, t.StateBefore.0, t.StateAfter.0)
            }
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
                let a = &*barrier.Anonymous.Aliasing;
                format!("before={:p} after={:p}",
                    a.pResourceBefore.as_ref().map_or(std::ptr::null_mut(), |r| r.as_raw()),
                    a.pResourceAfter.as_ref().map_or(std::ptr::null_mut(), |r| r.as_raw()))
            }
            D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                format!("resource={:p}", barrier.Anonymous.UAV.pResource.as_ref().map_or(std::ptr::null_mut(), |r| r.as_raw()))
            }
            _ => String::new(),
        }};
        tracing::warn!(reason, kind = barrier.Type.0, flags = barrier.Flags.0,
            details, "invalid legacy barrier skipped (first occurrence)");
    }
}

/// Reject barriers which the D3D12 runtime would reject at Close().
pub(crate) fn valid(barrier: &D3D12_RESOURCE_BARRIER) -> bool {
    let reason = unsafe {
        match barrier.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                let t = &*barrier.Anonymous.Transition;
                let resource = t.pResource.as_ref();
                if let Some(resource) = resource {
                    let desc = resource.GetDesc();
                    let before = t.StateBefore.0 as u32;
                    let after = t.StateAfter.0 as u32;
                    let write = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000;
                    let illegal = |bits: u32| {
                        let writes = bits & write;
                        writes != 0 && (bits != writes || writes.count_ones() != 1)
                    };
                    let shape = crate::resource::shape_of(resource, &desc);
                    let count = shape[0].saturating_mul(shape[1]).saturating_mul(shape[2]);
                    let mut heap = D3D12_HEAP_PROPERTIES::default();
                    let fixed_heap = resource.GetHeapProperties(Some(&mut heap), None).is_ok()
                        && (heap.Type == D3D12_HEAP_TYPE_UPLOAD || heap.Type == D3D12_HEAP_TYPE_READBACK);
                    if (barrier.Flags.0 & !3 != 0) || barrier.Flags.0 == 3 { Some("invalid transition barrier flags") }
                    else if before == after { Some("identical transition states") }
                    else if illegal(before) || illegal(after) { Some("combined write/read or multiple write states") }
                    else if t.Subresource != u32::MAX && t.Subresource >= count { Some("subresource outside resource") }
                    else if fixed_heap { Some("upload/readback heap transition") }
                    else if (before | after) & 0x2000 != 0 && desc.SampleDesc.Count <= 1 { Some("resolve source on single sample resource") }
                    else if (before | after) & 0x1000 != 0 && desc.SampleDesc.Count != 1 { Some("resolve destination on multisample resource") }
                    else if (before | after) & 0x100_0000 != 0 && !valid_shading_rate_image(&desc) {
                        Some("invalid shading rate source")
                    } else { None }
                } else { Some("null transition resource") }
            }
            D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                (barrier.Flags != D3D12_RESOURCE_BARRIER_FLAG_NONE).then_some("UAV barrier has flags")
            }
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
                let a = &*barrier.Anonymous.Aliasing;
                if barrier.Flags != D3D12_RESOURCE_BARRIER_FLAG_NONE { Some("aliasing barrier has flags") }
                else if a.pResourceBefore.as_ref().is_some_and(|r| !crate::poolheap::is_aliasable(r)) ||
                    a.pResourceAfter.as_ref().is_some_and(|r| !crate::poolheap::is_aliasable(r)) {
                    Some("committed resource in aliasing barrier")
                } else { None }
            }
            _ => Some("unknown barrier type"),
        }
    };
    if let Some(reason) = reason { warn_invalid(reason, barrier); false } else { true }
}

pub(crate) fn emit(list: &ID3D12GraphicsCommandList, barriers: &[D3D12_RESOURCE_BARRIER]) {
    let mut start = 0;
    for (index, barrier) in barriers.iter().enumerate() {
        if !valid(barrier) {
            if start < index { unsafe { list.ResourceBarrier(&barriers[start..index]) }; }
            start = index + 1;
        }
    }
    if start < barriers.len() { unsafe { list.ResourceBarrier(&barriers[start..]) }; }
}

fn subresources(sub: [u32; 6], [mips, slices, planes]: [u32; 3]) -> Vec<u32> {
    if sub[1] == 0 {
        if sub[0] == u32::MAX || sub[0] < mips.saturating_mul(slices).saturating_mul(planes) {
            return vec![sub[0]];
        }
        return Vec::new();
    }
    let mut indices = Vec::new();
    for plane in sub[4]..sub[4].saturating_add(sub[5]).min(planes) {
        for slice in sub[2]..sub[2].saturating_add(sub[3]).min(slices) {
            for mip in sub[0]..sub[0].saturating_add(sub[1]).min(mips) {
                indices.push(mip + slice * mips + plane * mips * slices);
            }
        }
    }
    indices
}

fn uav() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(None) }),
        },
    }
}

fn alias(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: ManuallyDrop::new(None),
                pResourceAfter: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

fn transition(resource: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES, sub: u32) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: sub,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

pub(super) fn record(list: &ID3D12GraphicsCommandList, globals: &[Global], textures: &[Texture]) {
    if !globals.is_empty() {
        emit(list, &[uav()]);
    }
    for t in textures {
        let Some(resource) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
        let desc = unsafe { resource.GetDesc() };
        let from = state_for_desc(t.layout[0], &desc);
        let to = state_for_desc(t.layout[1], &desc);
        if (t.layout[0] == LAYOUT_UNDEFINED || t.flags & 1 != 0)
            && crate::poolheap::is_aliasable(resource) {
            emit(list, &[alias(resource)]);
        }
        if from != to {
            let indices = if t.sub[0] == u32::MAX && t.sub[1] == 0 {
                vec![u32::MAX]
            } else {
                subresources(t.sub, crate::resource::shape_of(resource, &desc))
            };
            let barriers: Vec<_> = indices.into_iter().map(|sub| transition(resource, from, to, sub)).collect();
            if !barriers.is_empty() {
                emit(list, &barriers);
            }
        } else if from == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
            emit(list, &[uav()]);
        }
    }
}

#[derive(Default)]
pub(crate) struct Buffers {
    states: HashMap<usize, (ID3D12Resource, Option<D3D12_RESOURCE_STATES>)>,
}

fn buffer_state(who: Who) -> D3D12_RESOURCE_STATES {
    match who {
        Who::RootUav | Who::TableUav => D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        Who::CopyDest => D3D12_RESOURCE_STATE_COPY_DEST,
        _ => D3D12_RESOURCE_STATE_GENERIC_READ,
    }
}

impl Buffers {
    pub(crate) fn clear(&mut self) {
        self.states.clear();
    }

    pub(crate) fn use_buffer(&mut self, list: &ID3D12GraphicsCommandList, buffer: &ID3D12Resource, who: Who) {
        let (_, stored) = self.states.entry(buffer.as_raw() as usize).or_insert_with(|| {
            let mut heap = D3D12_HEAP_PROPERTIES::default();
            let desc = unsafe { buffer.GetDesc() };
            let ok = unsafe { buffer.GetHeapProperties(Some(&mut heap), None) }.is_ok();
            // A reserved buffer has no heap properties. Treat its initial
            // state as COMMON; upload and readback heaps have fixed states.
            let track = (!ok || heap.Type == D3D12_HEAP_TYPE_DEFAULT) &&
                desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0;
            (buffer.clone(), track.then_some(D3D12_RESOURCE_STATE_COMMON))
        });
        let Some(old) = *stored else { return };
        let next = buffer_state(who);
        if old != next {
            emit(list, &[crate::host::transition(buffer, old, next)]);
            *stored = Some(next);
        }
    }

    pub(crate) fn finish(&mut self, list: &ID3D12GraphicsCommandList) {
        let barriers: Vec<_> = self.states.drain().filter_map(|(_, (buffer, old))| {
            let old = old?;
            if old == D3D12_RESOURCE_STATE_COMMON { return None; }
            Some((buffer, old))
        }).collect();
        let transitions: Vec<_> = barriers.iter().map(|(buffer, old)| {
            crate::host::transition(buffer, *old, D3D12_RESOURCE_STATE_COMMON)
        }).collect();
        if !transitions.is_empty() {
            emit(list, &transitions);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_warp_copy_and_texture_transitions() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok() {
                if let Some(debug) = debug { debug.EnableDebugLayer(); }
            }
            let adapter: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>().unwrap().EnumWarpAdapter().unwrap();
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default()
            }).unwrap();
            let make = |desc: &D3D12_RESOURCE_DESC, heap_type, state| {
                let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
                let mut resource: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut resource).unwrap();
                resource.unwrap()
            };
            let buffer_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1,
                DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
            };
            let upload = make(&buffer_desc, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let back = make(&buffer_desc, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let card_desc = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..buffer_desc };
            let card = make(&card_desc, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).unwrap();
            std::ptr::write_bytes(ptr.cast::<u8>(), 0x5a, 256);
            upload.Unmap(0, None);
            let mut tracked = Buffers::default();
            tracked.use_buffer(&list, &card, Who::CopyDest);
            list.CopyBufferRegion(&card, 0, &upload, 0, 256);
            tracked.use_buffer(&list, &card, Who::CopySource);
            list.CopyBufferRegion(&back, 0, &card, 0, 256);
            tracked.finish(&list);
            let texture_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 32, Height: 32, MipLevels: 2,
                DepthOrArraySize: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..Default::default()
            };
            let src = make(&texture_desc, D3D12_HEAP_TYPE_DEFAULT, state(0, 0));
            let dst = make(&texture_desc, D3D12_HEAP_TYPE_DEFAULT, state(0, 0));
            let allocation = device.GetResourceAllocationInfo(0, &[texture_desc]);
            let mut heap: Option<ID3D12Heap> = None;
            device.CreateHeap(&D3D12_HEAP_DESC {
                SizeInBytes: allocation.SizeInBytes,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: allocation.Alignment,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            }, &mut heap).unwrap();
            let heap = heap.unwrap();
            let mut placed: Option<ID3D12Resource> = None;
            device.CreatePlacedResource(&heap, 0, &texture_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed).unwrap();
            let placed = placed.unwrap();
            assert!(crate::poolheap::mark_placed(&placed));
            assert!(!crate::poolheap::is_aliasable(&src));
            assert!(crate::poolheap::is_aliasable(&placed));
            let barrier = |resource: &ID3D12Resource, from, to| Texture {
                sync: [1, 1], access: [0, 0], layout: [from, to],
                resource: resource.as_raw(), sub: super::super::WHOLE, flags: 0,
            };
            record(&list, &[super::super::FULL], &[barrier(&src, 0, 7), barrier(&dst, 0, 8)]);
            list.CopyResource(&dst, &src);
            record(&list, &[], &[barrier(&src, 7, 0), barrier(&dst, 8, 1)]);
            record(&list, &[], &[barrier(&dst, 1, 0)]);
            for texture in [&src, &placed] {
                let mut discard = barrier(texture, LAYOUT_UNDEFINED, 7);
                discard.flags = 1;
                record(&list, &[], &[discard]);
                record(&list, &[], &[barrier(texture, 7, 0)]);
            }
            assert!(!valid(&alias(&src)));
            assert!(valid(&alias(&placed)));
            let mut same = transition(&src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COMMON, 0);
            assert!(!valid(&same));
            same.Anonymous.Transition.StateAfter = D3D12_RESOURCE_STATES(0x4 | 0x800);
            assert!(!valid(&same));
            let mut null = transition(&src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE, 0);
            null.Anonymous.Transition.pResource = ManuallyDrop::new(None);
            assert!(!valid(&null));
            let mut bad_uav = uav();
            bad_uav.Flags = D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY;
            assert!(!valid(&bad_uav));
            let mut bad_alias = alias(&placed);
            bad_alias.Flags = D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY;
            assert!(!valid(&bad_alias));
            assert!(!valid(&transition(&src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE, 99)));
            assert!(!valid(&transition(&upload, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_COPY_SOURCE, 0)));
            assert!(!valid(&transition(&src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RESOLVE_SOURCE, 0)));
            let single_source = state_for_desc(9, &texture_desc);
            assert_eq!(single_source, D3D12_RESOURCE_STATE_COMMON);
            let multisampled = D3D12_RESOURCE_DESC {
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..texture_desc
            };
            assert_eq!(state_for_desc(10, &multisampled), D3D12_RESOURCE_STATE_COMMON);
            let msaa = make(&multisampled, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            assert!(!valid(&transition(&msaa, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RESOLVE_DEST, 0)));
            assert_eq!(state_for_desc(11, &texture_desc), D3D12_RESOURCE_STATE_COMMON);
            let rate_desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UINT, MipLevels: 1, ..texture_desc };
            assert_eq!(state_for_desc(11, &rate_desc), D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE);
            let bad_rate_desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UINT, MipLevels: 2, ..texture_desc };
            assert_eq!(state_for_desc(11, &bad_rate_desc), D3D12_RESOURCE_STATE_COMMON);
            assert_eq!(state_for_desc(9, &multisampled), D3D12_RESOURCE_STATE_RESOLVE_SOURCE);
            assert_eq!(state_for_desc(10, &texture_desc), D3D12_RESOURCE_STATE_RESOLVE_DEST);
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let cmd: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cmd)]);
            queue.Signal(&fence, 1).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while fence.GetCompletedValue() < 1 {
                device.GetDeviceRemovedReason().unwrap();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            device.GetDeviceRemovedReason().unwrap();
            ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut ptr)).unwrap();
            assert_eq!(std::slice::from_raw_parts(ptr.cast::<u8>(), 256), &[0x5a; 256]);
            back.Unmap(0, None);
            if let Ok(info) = device.cast::<ID3D12InfoQueue>() {
                for i in 0..info.GetNumStoredMessages() {
                    let mut size = 0;
                    if info.GetMessage(i, None, &mut size).is_err() || size == 0 { continue; }
                    let mut storage = vec![0u64; size.div_ceil(8)];
                    let message = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    info.GetMessage(i, Some(message), &mut size).unwrap();
                    let message = &*message;
                    let body = std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength);
                    assert!(message.Severity.0 > D3D12_MESSAGE_SEVERITY_ERROR.0, "{}", String::from_utf8_lossy(body));
                }
            }
        }
    }

    #[test]
    fn legacy_layouts_and_ranges() {
        assert_eq!(state(0, 0), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(state(31, 0), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(state(u32::MAX, 0), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(state(2, 1), D3D12_RESOURCE_STATE_RENDER_TARGET);
        assert_eq!(state(20, 4), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        assert_eq!(state(8, 0), D3D12_RESOURCE_STATE_COPY_DEST);
        assert_eq!(state(22, 0), D3D12_RESOURCE_STATE_COPY_SOURCE);
        assert_eq!(state(19, 2).0, 0x8e0);
        assert_eq!(state(19, 8).0, 0x800);
        assert_eq!(subresources([u32::MAX, 0, 0, 0, 0, 0], [4, 3, 2]), [u32::MAX]);
        assert_eq!(subresources([1, 2, 1, 2, 1, 1], [4, 3, 2]), [17, 18, 21, 22]);
        assert!(subresources([24, 0, 0, 0, 0, 0], [4, 3, 2]).is_empty());
        assert_eq!(buffer_state(Who::RootUav), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        assert_eq!(buffer_state(Who::CopyDest), D3D12_RESOURCE_STATE_COPY_DEST);
        assert_eq!(buffer_state(Who::Indirect), D3D12_RESOURCE_STATE_GENERIC_READ);
    }
}
