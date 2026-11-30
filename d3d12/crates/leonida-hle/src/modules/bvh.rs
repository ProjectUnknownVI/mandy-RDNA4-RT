//! Wraps the title's `XboxBvhBuilder.dll` prebuild and batched-build imports
//! so `leonida_gpu::bvhsize` can supply upper bounds for compacted BVH sizes
//! before async GPU readbacks land (`LEONIDA_BVH_SIZES_BOUND`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

const DLL: &str = "xboxbvhbuilder.dll";

const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";
const BATCHED: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const BUILD: &str = "?BuildRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@IPEBUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC@@@Z";

static ORIGINAL: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

type Prebuild = unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, *mut u64);
type Batched = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void);
type Build = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u32, *const c_void);

unsafe extern "system" fn prebuild(this: *mut c_void, inputs: *const c_void, stream: *const c_void, info: *mut u64) {
    // SAFETY: slot holds the original bound function pointer.
    let original: Prebuild = unsafe { std::mem::transmute(ORIGINAL[0].load(Ordering::Acquire)) };
    // SAFETY: forwards the title's call unchanged.
    unsafe { original(this, inputs, stream, info) };
    if !info.is_null() {
        // SAFETY: `ResultDataMaxSizeInBytes` is the first `u64` of the output struct.
        let bound = unsafe { info.read_unaligned() };
        leonida_gpu::bvhsize::prebuilt(inputs as u64, bound);
    }
}

/// `sizeof(D3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2)`:
/// 48B `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC` + 4B count (+4B pad)
/// + 8B `pPostbuildInfoDescs` + 16B `D3D12XBOX_XDXR_STREAM_DESC`.
const BATCHED_DESC2_SIZE: usize = 80;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE`.
const PERFORM_UPDATE: u32 = 0x20;

unsafe fn query_exact_bound(
    this: *mut c_void,
    prebuild_fn: Prebuild,
    entry: *const u8,
    extra: *const c_void,
) -> Option<(u64, u64)> {
    // SAFETY: caller ensures `entry` points to at least 32 readable bytes
    // (`DestAccelerationStructureData` + 24B `Inputs`).
    let dest = unsafe { entry.cast::<u64>().read_unaligned() };
    if !(1u64 << 32..1u64 << 40).contains(&dest) || !dest.is_multiple_of(256) {
        return None;
    }
    let mut inputs = [0u8; 24];
    unsafe { std::ptr::copy_nonoverlapping(entry.add(8), inputs.as_mut_ptr(), 24) };
    let kind = u32::from_le_bytes(inputs[0..4].try_into().unwrap());
    let num_descs = u32::from_le_bytes(inputs[8..12].try_into().unwrap());
    let layout = u32::from_le_bytes(inputs[12..16].try_into().unwrap());
    if kind > 1 || layout > 1 || num_descs == 0 || num_descs > 1 << 20 {
        return None;
    }
    let flags = u32::from_le_bytes(inputs[4..8].try_into().unwrap()) & !PERFORM_UPDATE;
    inputs[4..8].copy_from_slice(&flags.to_le_bytes());
    let mut info = [0u64; 3];
    // SAFETY: `prebuild_fn` is the bound `GetRaytracingAccelerationStructurePrebuildInfo`
    // method on `this`, writing a 24-byte `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO`.
    unsafe { prebuild_fn(this, inputs.as_ptr().cast(), extra, info.as_mut_ptr()) };
    (info[0] > 0).then_some((dest, info[0]))
}

unsafe extern "system" fn batched(this: *mut c_void, list: *mut c_void, count: u32, descs: *const c_void) {
    let prebuild_ptr = ORIGINAL[0].load(Ordering::Acquire);
    if prebuild_ptr != 0 && !descs.is_null() && count > 0 {
        // SAFETY: `ORIGINAL[0]` holds the bound `Prebuild` routine.
        let prebuild_fn: Prebuild = unsafe { std::mem::transmute(prebuild_ptr) };
        let n = (count as usize).min(4096);
        let mut found = Vec::with_capacity(n);
        for k in 0..n {
            // SAFETY: `descs` is an array of `count` 80-byte `BATCHED_DESC2` entries.
            let entry = unsafe { descs.cast::<u8>().add(k * BATCHED_DESC2_SIZE) };
            let extra_size = unsafe { entry.add(64).cast::<usize>().read_unaligned() };
            let extra_ptr = unsafe { entry.add(72).cast::<usize>().read_unaligned() };
            let extra = if extra_size != 0 && extra_ptr != 0 {
                unsafe { entry.add(64).cast::<c_void>() }
            } else {
                std::ptr::null()
            };
            if let Some(pair) = unsafe { query_exact_bound(this, prebuild_fn, entry, extra) } {
                found.push(pair);
            }
        }
        if !found.is_empty() {
            leonida_gpu::bvhsize::record_batch(&found);
        } else {
            leonida_gpu::bvhsize::batch(descs as u64, count);
        }
    } else {
        leonida_gpu::bvhsize::batch(descs as u64, count);
    }
    // SAFETY: slot holds the original bound function pointer.
    let original: Batched = unsafe { std::mem::transmute(ORIGINAL[1].load(Ordering::Acquire)) };
    // SAFETY: forwards the title's call unchanged.
    unsafe { original(this, list, count, descs) };
}

unsafe extern "system" fn build(this: *mut c_void, list: *mut c_void, desc: *const c_void, count: u32, postbuild: *const c_void) {
    let prebuild_ptr = ORIGINAL[0].load(Ordering::Acquire);
    if prebuild_ptr != 0 && !desc.is_null() {
        // SAFETY: `ORIGINAL[0]` holds the bound `Prebuild` routine.
        let prebuild_fn: Prebuild = unsafe { std::mem::transmute(prebuild_ptr) };
        if let Some(pair) = unsafe { query_exact_bound(this, prebuild_fn, desc.cast(), std::ptr::null()) } {
            leonida_gpu::bvhsize::record_batch(&[pair]);
        } else {
            leonida_gpu::bvhsize::batch(desc as u64, 1);
        }
    } else {
        leonida_gpu::bvhsize::batch(desc as u64, 1);
    }
    // SAFETY: slot holds the original bound function pointer.
    let original: Build = unsafe { std::mem::transmute(ORIGINAL[2].load(Ordering::Acquire)) };
    // SAFETY: forwards the title's call unchanged.
    unsafe { original(this, list, desc, count, postbuild) };
}

fn ours(dll: &str, name: &str) -> Option<(usize, usize)> {
    if !dll.eq_ignore_ascii_case(DLL) {
        return None;
    }
    match name {
        PREBUILD => Some((prebuild as *const () as usize, 0)),
        BATCHED => Some((batched as *const () as usize, 1)),
        BUILD => Some((build as *const () as usize, 2)),
        _ => None,
    }
}

pub fn wrap_imports(base: usize, info: &leonida_pe::ImageInfo) -> usize {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    if !leonida_gpu::bvhsize::wanted() {
        return 0;
    }
    let mut wrapped = 0;
    for module in info.imports.iter().chain(&info.delay_imports) {
        for entry in &module.entries {
            let leonida_pe::ImportSymbol::Name { name, .. } = &entry.symbol else { continue };
            let Some((thunk, i)) = ours(&module.dll, name) else { continue };
            let slot = (base + entry.iat_slot_rva as usize) as *mut usize;
            // SAFETY: bound IAT slot of the mapped image.
            let was = unsafe { slot.read_volatile() };
            if was == 0 || was == thunk {
                continue;
            }
            ORIGINAL[i].store(was, Ordering::Release);
            let mut old = 0;
            // SAFETY: temporarily make the IAT slot writable and restore.
            unsafe {
                if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old) == 0 {
                    continue;
                }
                slot.write_volatile(thunk);
                VirtualProtect(slot.cast(), 8, old, &mut old);
            }
            wrapped += 1;
        }
    }
    tracing::info!(
        wrapped,
        "structure builder: prebuild answers and batched builds wrapped for compacted-size bounds (LEONIDA_BVH_SIZES_BOUND)"
    );
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_calls_are_ours_and_nothing_else() {
        assert_eq!(ours("XboxBvhBuilder.dll", PREBUILD).map(|o| o.1), Some(0));
        assert_eq!(ours("xboxbvhbuilder.dll", BATCHED).map(|o| o.1), Some(1));
        assert_eq!(ours("XboxBvhBuilder.dll", BUILD).map(|o| o.1), Some(2));
        assert!(ours("XboxBvhBuilder.dll", "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z").is_none());
        assert!(ours("other.dll", PREBUILD).is_none());
    }

    #[test]
    fn exact_bound_queries_prebuild_without_perform_update() {
        unsafe extern "system" fn mock_prebuild(
            _this: *mut c_void,
            inputs: *const c_void,
            _stream: *const c_void,
            info: *mut u64,
        ) {
            let flags = unsafe { inputs.cast::<u8>().add(4).cast::<u32>().read_unaligned() };
            assert_eq!(flags & PERFORM_UPDATE, 0, "PERFORM_UPDATE must be stripped");
            unsafe {
                info.write_unaligned(0x1_2000);
                info.add(1).write_unaligned(0x8000);
                info.add(2).write_unaligned(0x4000);
            }
        }
        let mut entry = [0u8; BATCHED_DESC2_SIZE];
        let dest = 0xd_6e75_a400u64;
        entry[0..8].copy_from_slice(&dest.to_le_bytes());
        entry[8..12].copy_from_slice(&1u32.to_le_bytes()); // BOTTOM_LEVEL
        entry[12..16].copy_from_slice(&(0x0b | PERFORM_UPDATE).to_le_bytes());
        entry[16..20].copy_from_slice(&1u32.to_le_bytes()); // NumDescs = 1
        entry[20..24].copy_from_slice(&0u32.to_le_bytes()); // ARRAY
        let got = unsafe { query_exact_bound(std::ptr::null_mut(), mock_prebuild, entry.as_ptr(), std::ptr::null()) };
        assert_eq!(got, Some((dest, 0x1_2000)));
    }
}
