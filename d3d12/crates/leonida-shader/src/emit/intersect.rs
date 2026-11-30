//! The console's ray-tracing node test, `image_bvh_intersect_ray` and
//! `image_bvh64_intersect_ray`, as inline DXIL: the host has no instruction
//! that tests one ray against one node of the title's own structures.
//!
//! [`crate::bvh`] says what the instruction computes and is the reference:
//! the code made here does the same float operations in the same order
//! (DXIL float operations carry no fast-math flags, so the host may not
//! reorder or fuse them), and the tests in `intersect_tests.rs` run it on
//! the card against the reference.
//!
//! The title's nodes are in title memory, named by address: they are read
//! through the host's copies of title memory ([`Lower::memory`]), one look
//! in its directory per node (two for a 128-byte box node).
//!
//! Shape of the code, under the instruction's lane guard:
//!
//! ```text
//! kind = pointer & 7
//! box (4, 5):  4 child pointers; 24 box floats (kind 5) or 24 halves widened (kind 4);
//!              four slab tests; the sorting network
//! triangle (0-3): the id dword, three vertices at the bytes it names; the watertight test
//! other (6, 7): a triangle miss
//! ```
//!
//! Each lane reads only the dwords its node's kind needs: 28 for a 32-bit
//! box node, 16 for a 16-bit one, 10 for a triangle.

use super::{Attr, Bin, Fields, Inst, Lower, Operand, Reg, Term, V, Why, flags, pred};
use crate::bvh;
use crate::resource::BvhNodes;

#[cfg(test)]
thread_local! {
    /// The tests' stand-in for title memory ([`Lower::bvh_memory`]): a
    /// heap slot holding a raw buffer, and the title address of its first
    /// byte. (The card tests have no host to keep copies of title memory
    /// and their directory.)
    pub(in crate::emit) static TEST_MEMORY: std::cell::Cell<Option<(u32, u64)>> =
        const { std::cell::Cell::new(None) };
    /// For AMD hardware BVH tests: guest base address mapped directly to the
    /// 64-bit host GPU VA stored at offset 0 of `SLOT_MEMORY`.
    pub(in crate::emit) static TEST_HW_BVH_BASE: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Where the instruction's node is.
#[derive(Clone, Copy)]
enum NodeAt {
    /// At this byte of a raw buffer of the host.
    Buffer { handle: V, byte: V },
    /// In title memory: the raw view of the host copy holding the node's
    /// first 64 bytes and the node's byte in it ([`Lower::bvh_memory`]),
    /// the node's address, for the second half of a 128-byte node, and
    /// whether there is a copy.
    Memory { handle: V, byte: V, low: V, high: V, mapped: V },
}

/// The ray operands, as floats.
struct Ray {
    extent: V,
    origin: [V; 3],
    direction: [V; 3],
    inverse: [V; 3],
}

impl<'a> Lower<'a> {
    /// `image_bvh_intersect_ray` and `image_bvh64_intersect_ray`.
    pub(super) fn bvh(&mut self, inst: &Inst, b: usize, i: usize) -> Result<(), Why> {
        let Fields::Image {
            data,
            addr,
            rsrc,
            dmask,
            a16,
            d16,
            tfe,
            lwe,
            ..
        } = &inst.fields
        else {
            unreachable!()
        };
        if *a16 || *d16 || *tfe || *lwe || *dmask != 0xf {
            return Err("a ray-tracing node test with 16-bit operands or a partial result");
        }
        let wide = inst.name() == "image_bvh64_intersect_ray";
        // Operand VGPRs in order: the node pointer (two dwords in the
        // 64-bit form), the ray's extent, origin, direction and inverse
        // direction.
        let mut regs = Vec::new();
        for a in addr {
            if let Operand::Vector { reg, dwords } = *a {
                regs.extend((0..dwords).map(|k| reg + k));
            }
        }
        if regs.len() != if wide { 12 } else { 11 } {
            return Err("a ray-tracing node test's operands");
        }
        let Operand::Vector { reg: dst, .. } = *data else {
            return Err("a ray-tracing node test's result");
        };
        let site = (b, i);
        let nodes = self
            .x
            .res
            .bvh
            .iter()
            .find(|n| n.0 == site)
            .map(|n| n.1)
            .ok_or("an untracked ray-tracing structure")?;
        let (sort, barycentrics) = match nodes {
            BvhNodes::Resource => (true, true),
            BvhNodes::Memory { word1, word3 } => (
                word1 & bvh::BOX_SORT != 0,
                word3 & bvh::RETURN_BARYCENTRICS != 0,
            ),
        };
        if !barycentrics {
            // Mode 0 returns a triangle id and a hit status in the last two
            // dwords; no program of the title asks for it.
            return Err("a ray-tracing structure that returns triangle ids");
        }
        let guard = self.guard(b, i)?;
        let mut x = Vec::with_capacity(regs.len());
        for &r in &regs {
            let v = inst.read(Reg::V(r)).ok_or("an unread operand")?;
            x.push(self.i32_of(v)?);
        }
        let pointer = x[0];
        let pointer_high = wide.then(|| x[1]);
        let f: Vec<V> = x[1 + usize::from(wide)..]
            .iter()
            .map(|&v| self.as_float(v))
            .collect();
        let ray = Ray {
            extent: f[0],
            origin: [f[1], f[2], f[3]],
            direction: [f[4], f[5], f[6]],
            inverse: [f[7], f[8], f[9]],
        };
        let hw_op = super::host_hw_bvh();
        if hw_op != 0
            && matches!(nodes, BvhNodes::Memory { .. })
        {
            let Operand::Scalar { code, .. } = *rsrc else {
                return Err("a ray-tracing structure descriptor not in SGPRs");
            };
            let mut words = [pointer; 2];
            for (k, w) in words.iter_mut().enumerate() {
                let v = inst
                    .read(Reg::S(code + k as u8))
                    .ok_or("an unread operand")?;
                *w = self.i32_of(v)?;
            }
            let (low, high) = self.bvh_address(words[0], words[1], pointer, pointer_high);
            let results = self.bvh_hw((low, high, pointer), &ray, sort, guard, hw_op);
            for (k, &r) in results.iter().enumerate() {
                self.write(inst, Reg::V(dst + k as u8), r, guard);
            }
            return Ok(());
        }
        let c = self.cur;
        let at = match nodes {
            BvhNodes::Resource => {
                let src = self
                    .descriptors
                    .get(&(site, false))
                    .copied()
                    .ok_or("an untracked ray-tracing structure")?;
                let handle = self.handle(site, src, false, (11, 0))?;
                // (pointer >> 3) << 6 from the buffer's start.
                let (kind_bits, k3) = (self.s.m.i32(!7), self.s.m.i32(3));
                let byte = self.s.m.bin(c, Bin::And, pointer, kind_bits);
                let byte = self.s.m.bin(c, Bin::Shl, byte, k3);
                NodeAt::Buffer { handle, byte }
            }
            BvhNodes::Memory { .. } => {
                let Operand::Scalar { code, .. } = *rsrc else {
                    return Err("a ray-tracing structure descriptor not in SGPRs");
                };
                let mut words = [pointer; 2];
                for (k, w) in words.iter_mut().enumerate() {
                    let v = inst
                        .read(Reg::S(code + k as u8))
                        .ok_or("an unread operand")?;
                    *w = self.i32_of(v)?;
                }
                let (low, high) = self.bvh_address(words[0], words[1], pointer, pointer_high);
                // One look for the node's copy, before the branches: a
                // node is 64 bytes on 64, so its first half lies in one
                // 64 KiB page whatever its kind.
                let (handle, byte, mapped) = self.bvh_memory(low, high, guard);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                }
            }
        };
        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;
        let (k4, k6, k7) = (self.s.m.i32(4), self.s.m.i32(6), self.s.m.i32(7));
        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let pair = self.s.m.bin(head, Bin::And, pointer, k6);
        let is_box = self.s.m.cmp(head, pred::EQ, pair, k4);
        let is_triangle = self.s.m.cmp(head, pred::IULT, kind, k4);
        let (box_block, leaf_block) = (self.s.m.new_block(), self.s.m.new_block());
        let (triangle_block, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s
            .m
            .terminate(head, Term::CondBr(is_box, box_block, leaf_block));
        self.s
            .m
            .terminate(leaf_block, Term::CondBr(is_triangle, triangle_block, join));
        self.cur = box_block;
        let boxes = self.bvh_boxes(at, kind, &ray, sort);
        let box_end = self.cur;
        self.s.m.terminate(box_end, Term::Br(join));
        self.cur = triangle_block;
        let triangle = self.bvh_triangle(at, kind, &ray);
        let triangle_end = self.cur;
        self.s.m.terminate(triangle_end, Term::Br(join));
        self.cur = join;
        // Kinds 6 and 7 (an instance, a procedural primitive): not known
        // what the console returns; the title's programs do not read it.
        let other = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let i32t = self.s.t.i32;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            self.s.m.set_phi(
                phi,
                vec![
                    (boxes[k], box_end),
                    (triangle[k], triangle_end),
                    (other[k], leaf_block),
                ],
            );
            results.push((phi, zero));
        }
        let results = self.end_guarded(gate, &results);
        for (k, &r) in results.iter().enumerate() {
            self.write(inst, Reg::V(dst + k as u8), r, guard);
        }
        Ok(())
    }

    /// Hardware BVH ray-node intersection via AMD D3D12 shader intrinsics
    /// (`AmdExtD3DShaderIntrinsics_IntersectBvhNode`, opcode `0x22`).
    fn bvh_hw(
        &mut self,
        (low, high, pointer): (V, V, V),
        ray: &Ray,
        sort: bool,
        guard: Option<V>,
        opcode: u8,
    ) -> Vec<V> {
        use super::super::bitcode::Tag;
        use super::super::shader::{
            BVH_CHECK_AT, MEMORY_FAULTS, MEMORY_PAGES, MEMORY_VA_OFFSET, SLOT_AMD_EXT, SLOT_FAULTS,
            SLOT_MEMORY,
        };

        let zero = self.s.m.i32(0);
        let gate = self.begin_guarded(guard);
        let head = self.cur;
        let i32t = self.s.t.i32;
        let (k4, k5, k6, k7) = (
            self.s.m.i32(4),
            self.s.m.i32(5),
            self.s.m.i32(6),
            self.s.m.i32(7),
        );
        let kind = self.s.m.bin(head, Bin::And, pointer, k7);
        let is_valid = self.s.m.cmp(head, pred::IULT, kind, k6);
        let lookup_block = self.s.m.new_block();
        let miss_block = self.s.m.new_block();
        let mapped_block = self.s.m.new_block();
        let hw_block = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(head, Term::CondBr(is_valid, lookup_block, join));

        self.cur = lookup_block;
        #[cfg(test)]
        let test_base = TEST_HW_BVH_BASE.get();
        #[cfg(not(test))]
        let test_base: Option<u64> = None;

        let directory = self.s.root_srv_handle(SLOT_MEMORY);
        let (iu, both, align) = (self.s.m.undef(i32t), self.s.m.i8(3), self.s.m.i32(4));
        let (page, va_lo, va_hi, within) = if let Some(base) = test_base {
            let entry = self.s.op(
                lookup_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[directory, zero, iu, both, align],
            );
            let f_lo = self.s.m.extract(lookup_block, entry, 0);
            let f_hi = self.s.m.extract(lookup_block, entry, 1);
            let va_lo = self.as_int(f_lo);
            let va_hi = self.as_int(f_hi);
            let base_lo = self.s.m.i32(base as u32);
            let base_hi = self.s.m.i32((base >> 32) as u32);
            let within = self.s.m.bin(lookup_block, Bin::Sub, low, base_lo);
            let in_lo = self.s.m.cmp(lookup_block, pred::IUGE, low, base_lo);
            let in_hi = self.s.m.cmp(lookup_block, pred::EQ, high, base_hi);
            let inside = self.s.m.bin(lookup_block, Bin::And, in_lo, in_hi);
            let va_lo = self.s.m.select(lookup_block, inside, va_lo, zero);
            let va_hi = self.s.m.select(lookup_block, inside, va_hi, zero);
            (zero, va_lo, va_hi, within)
        } else {
            let (k16, kff) = (self.s.m.i32(16), self.s.m.i32(0xFF));
            let p_lo = self.s.m.bin(lookup_block, Bin::LShr, low, k16);
            let p_hi = self.s.m.bin(lookup_block, Bin::And, high, kff);
            let p_hi = self.s.m.bin(lookup_block, Bin::Shl, p_hi, k16);
            let page = self.s.m.bin(lookup_block, Bin::Or, p_lo, p_hi);
            let last = self.s.m.i32(MEMORY_PAGES - 1);
            let page = self.s.op(
                lookup_block,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[page, last],
            );
            self.s.m.tag(page, Tag::Clamp);
            let k3 = self.s.m.i32(3);
            let off = self.s.m.bin(lookup_block, Bin::Shl, page, k3);
            let va_base = self.s.m.i32(MEMORY_VA_OFFSET);
            let va_at = self.s.m.bin(lookup_block, Bin::Add, off, va_base);
            let entry = self.s.op(
                lookup_block,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[directory, va_at, iu, both, align],
            );
            let f_lo = self.s.m.extract(lookup_block, entry, 0);
            let f_hi = self.s.m.extract(lookup_block, entry, 1);
            let va_lo = self.as_int(f_lo);
            let va_hi = self.as_int(f_hi);
            let k64k = self.s.m.i32(0xFFFF);
            let within = self.s.m.bin(lookup_block, Bin::And, low, k64k);
            (page, va_lo, va_hi, within)
        };
        let va_or = self.s.m.bin(lookup_block, Bin::Or, va_lo, va_hi);
        let mapped = self.s.m.cmp(lookup_block, pred::NE, va_or, zero);
        self.s
            .m
            .terminate(lookup_block, Term::CondBr(mapped, mapped_block, miss_block));

        // Unmapped page: record fault (in production) and return clean miss.
        self.cur = miss_block;
        if test_base.is_none() {
            let faults = self.s.root_uav_handle(SLOT_FAULTS);
            let places = self.s.m.i32(MEMORY_FAULTS - 1);
            let place = self.s.m.bin(miss_block, Bin::URem, page, places);
            let one = self.s.m.i32(1);
            let place = self.s.m.bin(miss_block, Bin::Add, place, one);
            let k2 = self.s.m.i32(2);
            let place = self.s.m.bin(miss_block, Bin::Shl, place, k2);
            let mask = self.s.m.i8(1);
            self.s.op(
                miss_block,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                self.s.t.void,
                140,
                &[faults, place, iu, page, iu, iu, iu, mask, align],
            );
        }
        let pair_miss = self.s.m.bin(miss_block, Bin::And, kind, k6);
        let is_box_miss = self.s.m.cmp(miss_block, pred::EQ, pair_miss, k4);
        let none_v = self.s.m.i32(bvh::NONE);
        let other = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        let miss_vals: [V; 4] =
            std::array::from_fn(|k| self.s.m.select(miss_block, is_box_miss, none_v, other[k]));
        self.s.m.terminate(miss_block, Term::Br(join));

        // Mapped page: verify 64-byte alignment and no 128-byte box32 page straddle.
        let mut sw_incoming: Vec<([V; 4], usize)> = Vec::new();
        self.cur = mapped_block;
        if test_base.is_some() {
            self.s.m.terminate(mapped_block, Term::Br(hw_block));
        } else {
            let mask63 = self.s.m.i32(63);
            let va_or_within = self.s.m.bin(mapped_block, Bin::Or, va_lo, within);
            let low6 = self.s.m.bin(mapped_block, Bin::And, va_or_within, mask63);
            let aligned = self.s.m.cmp(mapped_block, pred::EQ, low6, zero);
            let is_box32 = self.s.m.cmp(mapped_block, pred::EQ, kind, k5);
            let max_box32 = self.s.m.i32(0xFF80);
            let max_node64 = self.s.m.i32(0xFFC0);
            let max_within = self.s.m.select(mapped_block, is_box32, max_box32, max_node64);
            let fits_in_page = self.s.m.cmp(mapped_block, pred::IULE, within, max_within);
            let hw_ok = self.s.m.bin(mapped_block, Bin::And, aligned, fits_in_page);
            let hw_ok = match super::hw_bvh_nodes() {
                1 => {
                    let pair = self.s.m.bin(mapped_block, Bin::And, kind, k6);
                    let is_box = self.s.m.cmp(mapped_block, pred::EQ, pair, k4);
                    self.s.m.bin(mapped_block, Bin::And, hw_ok, is_box)
                }
                2 => {
                    let is_triangle = self.s.m.cmp(mapped_block, pred::IULT, kind, k4);
                    self.s.m.bin(mapped_block, Bin::And, hw_ok, is_triangle)
                }
                _ => hw_ok,
            };
            let sw_block = self.s.m.new_block();
            self.s
                .m
                .terminate(mapped_block, Term::CondBr(hw_ok, hw_block, sw_block));

            // Rare software fallback (<0.1% straddling box32 or unaligned host buffer).
            self.cur = sw_block;
            let (handle, byte, sw_mapped) = self.bvh_memory(low, high, None);
            let at = NodeAt::Memory {
                handle,
                byte,
                low,
                high,
                mapped: sw_mapped,
            };
            let sw_head = self.cur;
            let sw_pair = self.s.m.bin(sw_head, Bin::And, kind, k6);
            let sw_is_box = self.s.m.cmp(sw_head, pred::EQ, sw_pair, k4);
            let (sw_box_blk, sw_tri_blk) = (self.s.m.new_block(), self.s.m.new_block());
            self.s
                .m
                .terminate(sw_head, Term::CondBr(sw_is_box, sw_box_blk, sw_tri_blk));
            self.cur = sw_box_blk;
            let sw_boxes = self.bvh_boxes(at, kind, ray, sort);
            let sw_box_end = self.cur;
            self.s.m.terminate(sw_box_end, Term::Br(join));
            self.cur = sw_tri_blk;
            let sw_tri = self.bvh_triangle(at, kind, ray);
            let sw_tri_end = self.cur;
            self.s.m.terminate(sw_tri_end, Term::Br(join));
            sw_incoming.push((sw_boxes, sw_box_end));
            sw_incoming.push((sw_tri, sw_tri_end));
        }

        // Hardware BVH: nodePointer = ((page_va + within) >> 3) | kind.
        self.cur = hw_block;
        let i64t = self.s.m.int(64);
        let base_va = self.join64(va_lo, va_hi);
        let within64 = self.join64(within, zero);
        let node_va = self.s.m.bin(hw_block, Bin::Add, base_va, within64);
        let k3_64 = self.s.m.int_const(i64t, 3);
        let ptr_base = self.s.m.bin(hw_block, Bin::LShr, node_va, k3_64);
        let kind64 = self.join64(kind, zero);
        let node_ptr = self.s.m.bin(hw_block, Bin::Or, ptr_base, kind64);
        let (ptr_lo, ptr_hi) = self.split64(node_ptr);
        self.s.flags |= flags::INT64;

        let uav = self.s.root_uav_handle(SLOT_AMD_EXT);
        let phase0 = self.s.m.i32(0x5000_0000 | u32::from(opcode));
        let phase1 = self.s.m.i32(0x5100_0000 | u32::from(opcode));
        let flags_val = self.s.m.i32(u32::from(sort) | 2);
        let inverse = if super::hw_bvh_finite() {
            let (most, least) = (
                self.s.m.f32(f32::MAX.to_bits()),
                self.s.m.f32((-f32::MAX).to_bits()),
            );
            ray.inverse.map(|x| {
                let x = self.binary(35, x, least);
                self.binary(36, x, most)
            })
        } else {
            ray.inverse
        };
        let inputs: [V; 14] = [
            ptr_lo,
            ptr_hi,
            self.as_int(ray.extent),
            self.as_int(ray.origin[0]),
            self.as_int(ray.origin[1]),
            self.as_int(ray.origin[2]),
            self.as_int(ray.direction[0]),
            self.as_int(ray.direction[1]),
            self.as_int(ray.direction[2]),
            self.as_int(inverse[0]),
            self.as_int(inverse[1]),
            self.as_int(inverse[2]),
            flags_val,
            zero,
        ];
        for (idx, &val) in inputs.iter().enumerate() {
            let idx_v = self.s.m.i32(idx as u32);
            self.s.op(
                hw_block,
                "atomicCompareExchange.i32",
                Attr::NoUnwind,
                i32t,
                79,
                &[uav, phase0, iu, iu, idx_v, val],
            );
        }
        let hw_out: [V; 4] = std::array::from_fn(|idx| {
            let idx_v = self.s.m.i32(idx as u32);
            self.s.op(
                hw_block,
                "atomicCompareExchange.i32",
                Attr::NoUnwind,
                i32t,
                79,
                &[uav, phase1, iu, iu, idx_v, zero],
            )
        });

        let (hw_out, hw_end) = if super::hw_bvh_facing()
            || super::hw_bvh_misses()
            || super::hw_bvh_ahead()
            || super::hw_bvh_check()
        {
            let is_triangle = self.s.m.cmp(hw_block, pred::IULT, kind, k4);
            let (fix, after) = (self.s.m.new_block(), self.s.m.new_block());
            self.s
                .m
                .terminate(hw_block, Term::CondBr(is_triangle, fix, after));
            self.cur = fix;
            let c = fix;
            let (k0, k1, k2, k3) = (
                self.s.m.i32(0),
                self.s.m.i32(1),
                self.s.m.i32(2),
                self.s.m.i32(3),
            );
            let (inf, ninf) = (
                self.s.m.f32(f32::INFINITY.to_bits()),
                self.s.m.f32(f32::NEG_INFINITY.to_bits()),
            );
            let finite_of = |l: &mut Self, blk: usize, x: V| {
                let x = l.as_float(x);
                let b = l.s.m.cmp(blk, pred::OLT, x, inf);
                let a = l.s.m.cmp(blk, pred::OGT, x, ninf);
                l.s.m.bin(blk, Bin::And, a, b)
            };
            let t_ok = finite_of(self, c, hw_out[0]);
            let d_ok = finite_of(self, c, hw_out[1]);
            let i_fin = finite_of(self, c, hw_out[2]);
            let j_fin = finite_of(self, c, hw_out[3]);
            let d = self.as_float(hw_out[1]);
            let hi_f = self.as_float(hw_out[2]);
            let hj_f = self.as_float(hw_out[3]);
            let fzero_d = self.s.m.f32(0);
            let d_nonzero = self.s.m.cmp(c, pred::ONE, d, fzero_d);
            let raw_valid = self.s.m.bin(c, Bin::And, t_ok, d_ok);
            let raw_valid = self.s.m.bin(c, Bin::And, raw_valid, i_fin);
            let raw_valid = self.s.m.bin(c, Bin::And, raw_valid, j_fin);
            let raw_valid = self.s.m.bin(c, Bin::And, raw_valid, d_nonzero);

            // Reject behind-origin hits (t / d < 0) without any memory load.
            let (ahead_ok, behind) = if super::hw_bvh_ahead() {
                let k31 = self.s.m.i32(31);
                let x = self.s.m.bin(c, Bin::Xor, hw_out[0], hw_out[1]);
                let x = self.s.m.bin(c, Bin::LShr, x, k31);
                let signs = self.s.m.cmp(c, pred::NE, x, k0);
                let magnitude = self.s.m.i32(0x7FFF_FFFF);
                let tn = self.s.m.bin(c, Bin::And, hw_out[0], magnitude);
                let not_zero = self.s.m.cmp(c, pred::NE, tn, k0);
                let beh = self.s.m.bin(c, Bin::And, signs, not_zero);
                let beh = self.s.m.bin(c, Bin::And, beh, raw_valid);
                let tru = self.s.m.bool(true);
                let not_beh = self.s.m.bin(c, Bin::Xor, beh, tru);
                (not_beh, Some(beh))
            } else {
                (self.s.m.bool(true), None)
            };

            // Reject out-of-triangle barycentrics (u < 0 || v < 0 || u + v > 1)
            // without any memory load (small epsilon preserves exact edge hits).
            let ui = self.s.m.bin(c, Bin::Mul, hi_f, d);
            let vj = self.s.m.bin(c, Bin::Mul, hj_f, d);
            let u_ok = self.s.m.cmp(c, pred::OGE, ui, fzero_d);
            let v_ok = self.s.m.cmp(c, pred::OGE, vj, fzero_d);
            let a_hi = self.unary(6, hi_f);
            let a_hj = self.unary(6, hj_f);
            let a_hd = self.unary(6, d);
            let sum_uv = self.s.m.bin(c, Bin::Add, a_hi, a_hj);
            let bary_tol = self.s.m.f32(1.00001f32.to_bits());
            let bary_lim = self.s.m.bin(c, Bin::Mul, a_hd, bary_tol);
            let uv_ok = self.s.m.cmp(c, pred::OLE, sum_uv, bary_lim);
            let bary_ok = self.s.m.bin(c, Bin::And, u_ok, v_ok);
            let bary_ok = self.s.m.bin(c, Bin::And, bary_ok, uv_ok);

            let raw_hit = self.s.m.bin(c, Bin::And, raw_valid, ahead_ok);
            let raw_hit = self.s.m.bin(c, Bin::And, raw_hit, bary_ok);
            let miss = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));

            let do_check = super::hw_bvh_check() && test_base.is_none();
            if !do_check {
                // Fast production path: ~90% of triangle tests miss and skip the
                // `SLOT_MEMORY` directory lookup + `id_byte` load completely.
                let miss_out: [V; 4] = if super::hw_bvh_misses() { miss } else { hw_out };
                let hit_blk = self.s.m.new_block();
                self.s
                    .m
                    .terminate(fix, Term::CondBr(raw_hit, hit_blk, after));
                self.cur = hit_blk;
                let (handle, byte, mapped) = self.bvh_memory(low, high, None);
                let at = NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                };
                let id = self.bvh_node_words(at, None, 60, 1)[0];
                let c = self.cur;
                let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
                let id_byte = self.s.m.bin(c, Bin::LShr, id, shift);
                let i = self.s.m.bin(c, Bin::And, id_byte, k3);
                let j = self.s.m.bin(c, Bin::LShr, id_byte, k2);
                let j = self.s.m.bin(c, Bin::And, j, k3);
                let next = self.s.m.bin(c, Bin::Add, i, k1);
                let wraps = self.s.m.cmp(c, pred::EQ, i, k2);
                let next = self.s.m.select(c, wraps, k0, next);
                // Reject malformed/unused triangle slots (`i == j || i == 3 || j == 3`):
                // on RDNA 2 / SW-RT they degenerate to zero area and always miss, whereas
                // RDNA 4 hardware intersects the raw vertices and emits corrupted `(u, u)` hits.
                let i_ok = self.s.m.cmp(c, pred::IULT, i, k3);
                let j_ok = self.s.m.cmp(c, pred::IULT, j, k3);
                let ne_ij = self.s.m.cmp(c, pred::NE, i, j);
                let not_next = self.s.m.cmp(c, pred::NE, j, next);
                let valid_id = self.s.m.bin(c, Bin::And, i_ok, j_ok);
                let valid_id = self.s.m.bin(c, Bin::And, valid_id, ne_ij);
                let odd = self.s.m.bin(c, Bin::And, valid_id, not_next);
                let flip = if super::hw_bvh_facing() {
                    odd
                } else {
                    self.s.m.bool(false)
                };
                let (sign, none) = (self.s.m.i32(0x8000_0000), self.s.m.i32(0));
                let mask = self.s.m.select(c, flip, sign, none);
                let hit_out: [V; 4] = std::array::from_fn(|k| {
                    let flipped = self.s.m.bin(c, Bin::Xor, hw_out[k], mask);
                    self.s.m.select(c, valid_id, flipped, miss[k])
                });
                let hit_end = self.cur;
                self.s.m.terminate(hit_end, Term::Br(after));
                self.cur = after;
                let out: [V; 4] = std::array::from_fn(|k| {
                    let phi = self.s.m.phi(after, i32t);
                    self.s.m.set_phi(
                        phi,
                        vec![
                            (hw_out[k], hw_block),
                            (miss_out[k], fix),
                            (hit_out[k], hit_end),
                        ],
                    );
                    phi
                });
                (out, after)
            } else {
                // Diagnostic check (`LEONIDA_HW_BVH_CHECK=1`): always load the node so
                // software `bvh_triangle` runs alongside hardware for both `hw_only` and `sw_only`.
                let (handle, byte, mapped) = self.bvh_memory(low, high, None);
                let at = NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                };
                let id = self.bvh_node_words(at, None, 60, 1)[0];
                let c = self.cur;
                let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
                let id_byte = self.s.m.bin(c, Bin::LShr, id, shift);
                let i = self.s.m.bin(c, Bin::And, id_byte, k3);
                let j = self.s.m.bin(c, Bin::LShr, id_byte, k2);
                let j = self.s.m.bin(c, Bin::And, j, k3);
                let next = self.s.m.bin(c, Bin::Add, i, k1);
                let wraps = self.s.m.cmp(c, pred::EQ, i, k2);
                let next = self.s.m.select(c, wraps, k0, next);
                let i_ok = self.s.m.cmp(c, pred::IULT, i, k3);
                let j_ok = self.s.m.cmp(c, pred::IULT, j, k3);
                let ne_ij = self.s.m.cmp(c, pred::NE, i, j);
                let not_next = self.s.m.cmp(c, pred::NE, j, next);
                let valid_id = self.s.m.bin(c, Bin::And, i_ok, j_ok);
                let valid_id = self.s.m.bin(c, Bin::And, valid_id, ne_ij);
                let odd = self.s.m.bin(c, Bin::And, valid_id, not_next);
                let valid = self.s.m.bin(c, Bin::And, raw_hit, valid_id);
                let flip = self.s.m.bin(c, Bin::And, odd, valid);
                let flip = if super::hw_bvh_facing() {
                    flip
                } else {
                    self.s.m.bool(false)
                };
                let (sign, none) = (self.s.m.i32(0x8000_0000), self.s.m.i32(0));
                let mask = self.s.m.select(c, flip, sign, none);
                let fixed: [V; 4] = std::array::from_fn(|k| {
                    let flipped = self.s.m.bin(c, Bin::Xor, hw_out[k], mask);
                    if super::hw_bvh_misses() {
                        self.s.m.select(c, valid, flipped, miss[k])
                    } else {
                        self.s.m.select(c, valid_id, flipped, miss[k])
                    }
                });

                let sw = self.bvh_triangle(at, kind, ray);
                let c = self.cur;
                let (ht, hd, hi, hj) = (
                    self.as_float(fixed[0]),
                    self.as_float(fixed[1]),
                    self.as_float(fixed[2]),
                    self.as_float(fixed[3]),
                );
                let (st, sd, si, sj) = (
                    self.as_float(sw[0]),
                    self.as_float(sw[1]),
                    self.as_float(sw[2]),
                    self.as_float(sw[3]),
                );
                let fzero = self.s.m.f32(0);
                let abs = |l: &mut Self, x: V| {
                    let neg = l.s.m.bin(l.cur, Bin::Sub, fzero, x);
                    l.binary(35, x, neg)
                };
                let finite_f = |l: &mut Self, x: V| {
                    let b = l.s.m.cmp(l.cur, pred::OLT, x, inf);
                    let a = l.s.m.cmp(l.cur, pred::OGT, x, ninf);
                    l.s.m.bin(l.cur, Bin::And, a, b)
                };
                let hit_of = |l: &mut Self, t: V, d: V| {
                    let f = finite_f(l, t);
                    let dz = l.s.m.cmp(l.cur, pred::ONE, d, fzero);
                    l.s.m.bin(l.cur, Bin::And, f, dz)
                };
                let (hw_hit, sw_hit) = (hit_of(self, ht, hd), hit_of(self, st, sd));
                let tru = self.s.m.bool(true);
                let (no_hw, no_sw) = (
                    self.s.m.bin(c, Bin::Xor, hw_hit, tru),
                    self.s.m.bin(c, Bin::Xor, sw_hit, tru),
                );
                let both_hit = self.s.m.bin(c, Bin::And, hw_hit, sw_hit);
                let x = self.s.m.bin(c, Bin::Xor, fixed[1], sw[1]);
                let k31 = self.s.m.i32(31);
                let x = self.s.m.bin(c, Bin::LShr, x, k31);
                let signs = self.s.m.cmp(c, pred::NE, x, k0);
                let facing = self.s.m.bin(c, Bin::And, both_hit, signs);
                let near = |l: &mut Self, t: V, d: V| {
                    let (at_v, ad_v) = (abs(l, t), abs(l, d));
                    let k = l.s.m.f32(0.05f32.to_bits());
                    let lim = l.s.m.bin(l.cur, Bin::Mul, ad_v, k);
                    l.s.m.cmp(l.cur, pred::OLT, at_v, lim)
                };
                let hw_only = self.s.m.bin(c, Bin::And, hw_hit, no_sw);
                let sw_only = self.s.m.bin(c, Bin::And, sw_hit, no_hw);
                let hw_only_near = {
                    let hn = near(self, ht, hd);
                    self.s.m.bin(c, Bin::And, hw_only, hn)
                };
                let sw_only_near = {
                    let sn = near(self, st, sd);
                    self.s.m.bin(c, Bin::And, sw_only, sn)
                };
                let scale = {
                    let p = self.s.m.bin(c, Bin::Mul, hd, sd);
                    abs(self, p)
                };
                let differs = |l: &mut Self, a: V, b: V, tol: f32, base: V| {
                    let x = l.s.m.bin(l.cur, Bin::Mul, a, sd);
                    let y = l.s.m.bin(l.cur, Bin::Mul, b, hd);
                    let diff = l.s.m.bin(l.cur, Bin::Sub, x, y);
                    let diff = abs(l, diff);
                    let k = l.s.m.f32(tol.to_bits());
                    let lim = l.s.m.bin(l.cur, Bin::Mul, base, k);
                    l.s.m.cmp(l.cur, pred::OGT, diff, lim)
                };
                let t_scale = {
                    let x = self.s.m.bin(c, Bin::Mul, ht, sd);
                    let x = abs(self, x);
                    self.s.m.bin(c, Bin::Add, x, scale)
                };
                let same_side = self.s.m.bin(c, Bin::Xor, signs, tru);
                let both_same = self.s.m.bin(c, Bin::And, both_hit, same_side);
                let t_differs = {
                    let d = differs(self, ht, st, 1e-3, t_scale);
                    self.s.m.bin(c, Bin::And, both_same, d)
                };
                let uv_differs = {
                    let u_d = differs(self, hi, si, 1e-3, scale);
                    let v_d = differs(self, hj, sj, 1e-3, scale);
                    let uv = self.s.m.bin(c, Bin::Or, u_d, v_d);
                    self.s.m.bin(c, Bin::And, both_same, uv)
                };
                let hw_only_bary_out = {
                    let ui = self.s.m.bin(c, Bin::Mul, hi, hd);
                    let vj = self.s.m.bin(c, Bin::Mul, hj, hd);
                    let u_neg = self.s.m.cmp(c, pred::OLT, ui, fzero);
                    let v_neg = self.s.m.cmp(c, pred::OLT, vj, fzero);
                    let a_hi = abs(self, hi);
                    let a_hj = abs(self, hj);
                    let a_hd = abs(self, hd);
                    let sum_uv = self.s.m.bin(c, Bin::Add, a_hi, a_hj);
                    let over = self.s.m.cmp(c, pred::OGT, sum_uv, a_hd);
                    let out = self.s.m.bin(c, Bin::Or, u_neg, v_neg);
                    let out = self.s.m.bin(c, Bin::Or, out, over);
                    self.s.m.bin(c, Bin::And, hw_only, out)
                };
                let hw_only_bad_id = {
                    let eq_ij = self.s.m.cmp(c, pred::EQ, i, j);
                    let i3 = self.s.m.cmp(c, pred::EQ, i, k3);
                    let j3 = self.s.m.cmp(c, pred::EQ, j, k3);
                    let bad = self.s.m.bin(c, Bin::Or, eq_ij, i3);
                    let bad = self.s.m.bin(c, Bin::Or, bad, j3);
                    self.s.m.bin(c, Bin::And, hw_only, bad)
                };
                let hw_only_bad_ray = {
                    let d0 = abs(self, ray.direction[0]);
                    let d1 = abs(self, ray.direction[1]);
                    let d2 = abs(self, ray.direction[2]);
                    let dsum = self.s.m.bin(c, Bin::Add, d0, d1);
                    let dsum = self.s.m.bin(c, Bin::Add, dsum, d2);
                    let dir_zero = self.s.m.cmp(c, pred::OLE, dsum, fzero);
                    let dir_fin = finite_f(self, dsum);
                    let dir_bad = self.s.m.bin(c, Bin::Xor, dir_fin, tru);
                    let dir_bad = self.s.m.bin(c, Bin::Or, dir_zero, dir_bad);
                    let i0 = finite_f(self, ray.inverse[0]);
                    let i1 = finite_f(self, ray.inverse[1]);
                    let i2 = finite_f(self, ray.inverse[2]);
                    let inv_ok = self.s.m.bin(c, Bin::And, i0, i1);
                    let inv_ok = self.s.m.bin(c, Bin::And, inv_ok, i2);
                    let inv_bad = self.s.m.bin(c, Bin::Xor, inv_ok, tru);
                    let bad = self.s.m.bin(c, Bin::Or, dir_bad, inv_bad);
                    self.s.m.bin(c, Bin::And, hw_only, bad)
                };
                let hw_only_t_oob = {
                    let a_ht = abs(self, ht);
                    let a_hd = abs(self, hd);
                    let lim = self.s.m.bin(c, Bin::Mul, ray.extent, a_hd);
                    let oob = self.s.m.cmp(c, pred::OGT, a_ht, lim);
                    self.s.m.bin(c, Bin::And, hw_only, oob)
                };

                let faults = self.s.root_uav_handle(SLOT_FAULTS);
                let (add, one) = (self.s.m.i32(0), self.s.m.i32(1));
                for (k, cond) in [
                    tru,
                    both_hit,
                    facing,
                    hw_only,
                    hw_only_near,
                    sw_only,
                    sw_only_near,
                    t_differs,
                    uv_differs,
                    behind.unwrap_or(self.s.m.bool(false)),
                    hw_only_bary_out,
                    hw_only_bad_id,
                    hw_only_bad_ray,
                    hw_only_t_oob,
                ]
                .into_iter()
                .enumerate()
                {
                    let c = self.cur;
                    let value = self.s.m.select(c, cond, one, k0);
                    let byte = self.s.m.i32(4 * (BVH_CHECK_AT + k as u32));
                    self.s.op(
                        c,
                        "atomicBinOp.i32",
                        Attr::NoUnwind,
                        i32t,
                        78,
                        &[faults, add, byte, iu, iu, value],
                    );
                }

                let not_bad_id = self.s.m.bin(c, Bin::Xor, hw_only_bad_id, tru);
                let sample_want = self.s.m.bin(c, Bin::And, hw_only, not_bad_id);
                let sample_val = self.s.m.select(c, sample_want, one, k0);
                let sample_cnt_byte = self.s.m.i32(4 * (BVH_CHECK_AT + 15));
                self.s.op(
                    c,
                    "atomicBinOp.i32",
                    Attr::NoUnwind,
                    i32t,
                    78,
                    &[faults, add, sample_cnt_byte, iu, iu, sample_val],
                );
                let (try_latch, write_sample, after_sample) = (
                    self.s.m.new_block(),
                    self.s.m.new_block(),
                    self.s.m.new_block(),
                );
                self.s.m.terminate(c, Term::CondBr(sample_want, try_latch, after_sample));
                let latch_byte = self.s.m.i32(4 * (BVH_CHECK_AT + 14));
                let prev = self.s.op(
                    try_latch,
                    "atomicCompareExchange.i32",
                    Attr::NoUnwind,
                    i32t,
                    79,
                    &[faults, latch_byte, iu, iu, k0, one],
                );
                let won = self.s.m.cmp(try_latch, pred::EQ, prev, k0);
                self.s.m.terminate(try_latch, Term::CondBr(won, write_sample, after_sample));
                let k8 = self.s.m.i32(8);
                let kff = self.s.m.i32(0xff);
                let kind_hi = self.s.m.bin(write_sample, Bin::Shl, kind, k8);
                let id_lo = self.s.m.bin(write_sample, Bin::And, id_byte, kff);
                let meta = self.s.m.bin(write_sample, Bin::Or, kind_hi, id_lo);
                self.cur = write_sample;
                let sample_words: [V; 16] = [
                    fixed[0],
                    fixed[1],
                    fixed[2],
                    fixed[3],
                    sw[0],
                    sw[1],
                    sw[2],
                    sw[3],
                    self.as_int(ray.origin[0]),
                    self.as_int(ray.origin[1]),
                    self.as_int(ray.origin[2]),
                    self.as_int(ray.direction[0]),
                    self.as_int(ray.direction[1]),
                    self.as_int(ray.direction[2]),
                    self.as_int(ray.extent),
                    meta,
                ];
                let mask1 = self.s.m.i8(1);
                let align4 = self.s.m.i32(4);
                for (k, &word) in sample_words.iter().enumerate() {
                    let sbyte = self.s.m.i32(4 * (BVH_CHECK_AT + 16 + k as u32));
                    self.s.op(
                        write_sample,
                        "rawBufferStore.i32",
                        Attr::NoUnwind,
                        self.s.t.void,
                        140,
                        &[faults, sbyte, iu, word, iu, iu, iu, mask1, align4],
                    );
                }
                self.s.m.terminate(write_sample, Term::Br(after_sample));
                self.cur = after_sample;
                let fix_end = self.cur;
                self.s.m.terminate(fix_end, Term::Br(after));
                self.cur = after;
                let out: [V; 4] = std::array::from_fn(|k| {
                    let phi = self.s.m.phi(after, i32t);
                    self.s
                        .m
                        .set_phi(phi, vec![(hw_out[k], hw_block), (fixed[k], fix_end)]);
                    phi
                });
                (out, after)
            }
        } else {
            (hw_out, hw_block)
        };
        self.s.m.terminate(hw_end, Term::Br(join));

        let user_node = bvh::MISS.map(|f| self.s.m.i32(f.to_bits()));
        self.cur = join;
        let mut results = Vec::with_capacity(4);
        for k in 0..4 {
            let phi = self.s.m.phi(join, i32t);
            let mut inc = vec![
                (user_node[k], head),
                (miss_vals[k], miss_block),
                (hw_out[k], hw_end),
            ];
            for &(vals, blk) in &sw_incoming {
                inc.push((vals[k], blk));
            }
            self.s.m.set_phi(phi, inc);
            results.push((phi, zero));
        }
        self.end_guarded(gate, &results)
    }

    /// Title memory at `low`/`high` for a node's bytes: the raw view of the
    /// host copy holding the address and the byte in that view
    /// ([`Lower::memory`]: a page the host has no copy of reads zeros and
    /// is left for the host to fetch, for lanes that run).
    fn bvh_memory(&mut self, low: V, high: V, guard: Option<V>) -> (V, V, V) {
        #[cfg(test)]
        if let Some((slot, base)) = TEST_MEMORY.get() {
            // The buffer at heap slot `slot` holds the bytes from title
            // address `base` on; any other address reads past its end,
            // which is zeros.
            let c = self.cur;
            let slot = self.s.m.i32(slot);
            let handle = self.s.heap_handle(c, slot, false, false, (11, 0));
            let (base_low, base_high) =
                (self.s.m.i32(base as u32), self.s.m.i32((base >> 32) as u32));
            let at = self.s.m.bin(c, Bin::Sub, low, base_low);
            let in_low = self.s.m.cmp(c, pred::IUGE, low, base_low);
            let in_high = self.s.m.cmp(c, pred::EQ, high, base_high);
            let inside = self.s.m.bin(c, Bin::And, in_low, in_high);
            let outside = self.s.m.i32(0xffff_ff00);
            let at = self.s.m.select(c, inside, at, outside);
            return (handle, at, inside);
        }
        let (handle, byte) = self.memory(low, high, guard, false);
        let mapped = self.page_there.expect("memory says");
        (handle, byte, mapped)
    }

    /// The second 64 bytes of a 128-byte node: in a page, and in a copy, of
    /// their own maybe. Goes on in another block.
    fn bvh_second_half(&mut self, at: NodeAt) -> NodeAt {
        match at {
            NodeAt::Buffer { handle, byte } => {
                let size = self.s.m.i32(64);
                let byte = self.s.m.bin(self.cur, Bin::Add, byte, size);
                NodeAt::Buffer { handle, byte }
            }
            NodeAt::Memory { low, high, .. } => {
                let (low, high) = self.address_plus(low, high, 64);
                // Every lane in this block runs the instruction.
                let (handle, byte, mapped) = self.bvh_memory(low, high, None);
                NodeAt::Memory {
                    handle,
                    byte,
                    low,
                    high,
                    mapped,
                }
            }
        }
    }

    /// `count` dwords of 64 bytes of a node from their byte `base` + `offset`
    /// (`base` computed, `offset` fixed), read four at a time.
    fn bvh_node_words(&mut self, at: NodeAt, base: Option<V>, offset: u32, count: u32) -> Vec<V> {
        let (undef, align) = (self.s.m.undef(self.s.t.i32), self.s.m.i32(4));
        let (handle, start_byte) = match at {
            NodeAt::Buffer { handle, byte } | NodeAt::Memory { handle, byte, .. } => (handle, byte),
        };
        let mut out = Vec::with_capacity(count as usize);
        for start in (0..count).step_by(4) {
            let n = (count - start).min(4);
            let node_byte = offset + 4 * start;
            let mut byte = start_byte;
            let c = self.cur;
            if let Some(b) = base {
                byte = self.s.m.bin(c, Bin::Add, byte, b);
            }
            let k = self.s.m.i32(node_byte);
            let byte = self.s.m.bin(c, Bin::Add, byte, k);
            let mask = self.s.m.i8((1u8 << n) - 1);
            let r = self.s.op(
                c,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                self.s.t.res_ret,
                139,
                &[handle, byte, undef, mask, align],
            );
            for k in 0..n {
                let f = self.s.m.extract(c, r, k);
                out.push(self.as_int(f));
            }
        }
        out
    }

    /// The node's title address, [`bvh::node_address`]: the descriptor's
    /// base (dword 0 and the low byte of dword 1, in 256-byte units) plus
    /// `(pointer >> 3) << 6`.
    fn bvh_address(&mut self, word0: V, word1: V, pointer: V, pointer_high: Option<V>) -> (V, V) {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let (zero, byte) = (self.s.m.i32(0), self.s.m.i32(0xff));
        let base_high = self.s.m.bin(c, Bin::And, word1, byte);
        let base = self.join64(word0, base_high);
        let k8 = self.s.m.int_const(i64t, 8);
        let base = self.s.m.bin(c, Bin::Shl, base, k8);
        let p = self.join64(pointer, pointer_high.unwrap_or(zero));
        let (k3, k6) = (self.s.m.int_const(i64t, 3), self.s.m.int_const(i64t, 6));
        let p = self.s.m.bin(c, Bin::LShr, p, k3);
        let p = self.s.m.bin(c, Bin::Shl, p, k6);
        let a = self.s.m.bin(c, Bin::Add, base, p);
        self.s.flags |= flags::INT64;
        self.split64(a)
    }

    /// The box test ([`bvh::boxes`]): four result dwords. Starts in the
    /// current block and leaves `self.cur` at the block it ends in.
    fn bvh_boxes(&mut self, at: NodeAt, kind: V, ray: &Ray, sort: bool) -> [V; 4] {
        let head = self.cur;
        let children = self.bvh_node_words(at, None, 0, 4);
        let k5 = self.s.m.i32(5);
        let wide = self.s.m.cmp(head, pred::EQ, kind, k5);
        let (wide_block, half_block) = (self.s.m.new_block(), self.s.m.new_block());
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(head, Term::CondBr(wide, wide_block, half_block));
        // 32-bit floats: 24 dwords from byte 16.
        self.cur = wide_block;
        let k16 = self.s.m.i32(16);
        let mut words = self.bvh_node_words(at, None, 16, 12);
        let second = self.bvh_second_half(at);
        words.extend(self.bvh_node_words(second, None, 0, 12));
        let floats: Vec<V> = words.iter().map(|&w| self.as_float(w)).collect();
        // (The look for the second half goes on in another block.)
        let wide_block = self.cur;
        self.s.m.terminate(wide_block, Term::Br(join));
        // 16-bit floats: 24 halves in 12 dwords from byte 16, the low half
        // of a dword first.
        self.cur = half_block;
        let words = self.bvh_node_words(at, None, 16, 12);
        let f32t = self.s.t.f32;
        let mut halves = Vec::with_capacity(24);
        for n in 0..24 {
            let mut h = words[n / 2];
            if n % 2 == 1 {
                h = self.s.m.bin(half_block, Bin::LShr, h, k16);
            }
            // The conversion reads the low 16 bits.
            halves.push(self.s.op(
                half_block,
                "legacyF16ToF32",
                Attr::ReadNone,
                f32t,
                131,
                &[h],
            ));
        }
        self.s.m.terminate(half_block, Term::Br(join));
        self.cur = join;
        // A page that is not there reads zeros, which are a child and a box:
        // no child of it is hit. (The last two boxes of a 128-byte node are in
        // its second half.)
        let there = match (at, second) {
            (NodeAt::Memory { mapped: first, .. }, NodeAt::Memory { mapped: last, .. }) => {
                let i1t = self.s.m.type_of(first);
                let mapped = self.s.m.phi(join, i1t);
                self.s
                    .m
                    .set_phi(mapped, vec![(last, wide_block), (first, half_block)]);
                let both = self.s.m.bin(join, Bin::And, first, mapped);
                Some([first, first, both, both])
            }
            _ => None,
        };
        let mut coords = Vec::with_capacity(24);
        for n in 0..24 {
            let phi = self.s.m.phi(join, f32t);
            self.s
                .m
                .set_phi(phi, vec![(floats[n], wide_block), (halves[n], half_block)]);
            coords.push(phi);
        }
        // The inverse direction held finite ([`bvh::boxes`]).
        let (most, least) = (
            self.s.m.f32(f32::MAX.to_bits()),
            self.s.m.f32((-f32::MAX).to_bits()),
        );
        let inverse = ray.inverse.map(|x| {
            let x = self.binary(35, x, least);
            self.binary(36, x, most)
        });
        let c = join;
        let (none, infinity, fzero) = (
            self.s.m.i32(bvh::NONE),
            self.s.m.f32(f32::INFINITY.to_bits()),
            self.s.m.f32(0),
        );
        let mut ids = [none; 4];
        let mut distances = [infinity; 4];
        for n in 0..4 {
            let bx = &coords[6 * n..6 * n + 6];
            let (mut near, mut far) = ([fzero; 3], [fzero; 3]);
            for a in 0..3 {
                let low = self.s.m.bin(c, Bin::Sub, bx[a], ray.origin[a]);
                let low = self.s.m.bin(c, Bin::Mul, low, inverse[a]);
                let high = self.s.m.bin(c, Bin::Sub, bx[3 + a], ray.origin[a]);
                let high = self.s.m.bin(c, Bin::Mul, high, inverse[a]);
                near[a] = self.binary(36, low, high);
                far[a] = self.binary(35, low, high);
            }
            let enter = self.binary(35, near[0], near[1]);
            let enter = self.binary(35, enter, near[2]);
            let leave = self.binary(36, far[0], far[1]);
            let leave = self.binary(36, leave, far[2]);
            let from = self.binary(35, enter, fzero);
            // Ordered compares: a NaN anywhere is a miss.
            let through = self.s.m.cmp(c, pred::OGE, leave, from);
            let before = self.s.m.cmp(c, pred::OLT, enter, ray.extent);
            let off = self.is_nan_f32(bx[0]);
            let on = self.s.m.bool(true);
            let on = self.s.m.bin(c, Bin::Xor, off, on);
            let hit = self.s.m.bin(c, Bin::And, through, before);
            let hit = self.s.m.bin(c, Bin::And, hit, on);
            let child = self.s.m.cmp(c, pred::NE, children[n], none);
            let hit = self.s.m.bin(c, Bin::And, hit, child);
            let hit = match there {
                Some(there) => self.s.m.bin(c, Bin::And, hit, there[n]),
                None => hit,
            };
            ids[n] = self.s.m.select(c, hit, children[n], none);
            distances[n] = self.s.m.select(c, hit, enter, infinity);
        }
        if sort {
            for (a, b) in [(0, 1), (2, 3), (0, 2), (1, 3), (1, 2)] {
                let swap = self.s.m.cmp(c, pred::OLT, distances[b], distances[a]);
                let (da, db) = (distances[a], distances[b]);
                distances[a] = self.s.m.select(c, swap, db, da);
                distances[b] = self.s.m.select(c, swap, da, db);
                let (ia, ib) = (ids[a], ids[b]);
                ids[a] = self.s.m.select(c, swap, ib, ia);
                ids[b] = self.s.m.select(c, swap, ia, ib);
            }
        }
        ids
    }

    /// The triangle test ([`bvh::triangle`] of [`bvh::triangle_vertices`]):
    /// four result dwords, made in the current block.
    fn bvh_triangle(&mut self, at: NodeAt, kind: V, ray: &Ray) -> [V; 4] {
        let c = self.cur;
        let k = |l: &mut Self, v: u32| l.s.m.i32(v);
        // The triangle's byte of the dword at byte 60: which of its
        // vertices barycentric I and J weigh.
        let id = self.bvh_node_words(at, None, 60, 1)[0];
        let (k2, k3, k12, k15) = (k(self, 2), k(self, 3), k(self, 12), k(self, 15));
        let shift = self.s.m.bin(c, Bin::Shl, kind, k3);
        let id = self.s.m.bin(c, Bin::LShr, id, shift);
        let i = self.s.m.bin(c, Bin::And, id, k3);
        let j = self.s.m.bin(c, Bin::LShr, id, k2);
        let j = self.s.m.bin(c, Bin::And, j, k3);
        let first = self.s.m.bin(c, Bin::Sub, k3, i);
        let first = self.s.m.bin(c, Bin::Sub, first, j);
        let first = self.s.m.bin(c, Bin::And, first, k3);
        // The node's vertices the triangle is made of, four bits each.
        let (k0, k1) = (k(self, 0), k(self, 1));
        let maps: [V; 4] = std::array::from_fn(|n| k(self, bvh::vertex_map(n as u32)));
        let (is0, is1, is2) = (
            self.s.m.cmp(c, pred::EQ, kind, k0),
            self.s.m.cmp(c, pred::EQ, kind, k1),
            self.s.m.cmp(c, pred::EQ, kind, k2),
        );
        let map = self.s.m.select(c, is2, maps[2], maps[3]);
        let map = self.s.m.select(c, is1, maps[1], map);
        let map = self.s.m.select(c, is0, maps[0], map);
        let mut p = Vec::with_capacity(3);
        for n in [first, i, j] {
            let nibble = self.s.m.bin(c, Bin::Shl, n, k2);
            let vertex = self.s.m.bin(c, Bin::LShr, map, nibble);
            let vertex = self.s.m.bin(c, Bin::And, vertex, k15);
            let byte = self.s.m.bin(c, Bin::Mul, vertex, k12);
            let words = self.bvh_node_words(at, Some(byte), 0, 3);
            // Relative to the ray's origin.
            let r: Vec<V> = (0..3)
                .map(|a| {
                    let f = self.as_float(words[a]);
                    self.s.m.bin(c, Bin::Sub, f, ray.origin[a])
                })
                .collect();
            p.push([r[0], r[1], r[2]]);
        }
        // The ray's largest axis z, and x and y after it in an order that
        // keeps the winding.
        let fzero = self.s.m.f32(0);
        let size = ray.direction.map(|d| self.unary(6, d));
        let xy = self.s.m.cmp(c, pred::OGE, size[0], size[1]);
        let xz = self.s.m.cmp(c, pred::OGE, size[0], size[2]);
        let yz = self.s.m.cmp(c, pred::OGE, size[1], size[2]);
        let z0 = self.s.m.bin(c, Bin::And, xy, xz);
        let on = self.s.m.bool(true);
        let not_xy = self.s.m.bin(c, Bin::Xor, xy, on);
        let z1 = self.s.m.bin(c, Bin::And, not_xy, yz);
        // Component (kz + n) % 3 of `q`.
        let pick = |l: &mut Self, q: [V; 3], n: usize| {
            let rest = l.s.m.select(c, z1, q[(1 + n) % 3], q[(2 + n) % 3]);
            l.s.m.select(c, z0, q[n % 3], rest)
        };
        let dz = pick(self, ray.direction, 0);
        let backwards = self.s.m.cmp(c, pred::OLT, dz, fzero);
        // (x, y, z) of `q`: the two after the largest axis, swapped for a
        // ray that runs backwards along it.
        let axes = |l: &mut Self, q: [V; 3]| {
            let (x, y) = (pick(l, q, 1), pick(l, q, 2));
            [
                l.s.m.select(c, backwards, y, x),
                l.s.m.select(c, backwards, x, y),
                pick(l, q, 0),
            ]
        };
        let d = axes(self, ray.direction);
        let sz = pick(self, ray.inverse, 0);
        let sx = self.s.m.bin(c, Bin::Mul, d[0], sz);
        let sy = self.s.m.bin(c, Bin::Mul, d[1], sz);
        let mut sheared = Vec::with_capacity(3);
        for r in p {
            let r = axes(self, r);
            let x = self.s.m.bin(c, Bin::Mul, sx, r[2]);
            let x = self.s.m.bin(c, Bin::Sub, r[0], x);
            let y = self.s.m.bin(c, Bin::Mul, sy, r[2]);
            let y = self.s.m.bin(c, Bin::Sub, r[1], y);
            let z = self.s.m.bin(c, Bin::Mul, sz, r[2]);
            sheared.push((x, y, z));
        }
        let [(ax, ay, az), (bx, by, bz), (cx, cy, cz)] = sheared[..] else {
            unreachable!()
        };
        // p * q - r * s.
        let cross = |l: &mut Self, p: V, q: V, r: V, s: V| {
            let a = l.s.m.bin(c, Bin::Mul, p, q);
            let b = l.s.m.bin(c, Bin::Mul, r, s);
            l.s.m.bin(c, Bin::Sub, a, b)
        };
        let u = cross(self, cx, by, cy, bx);
        let v = cross(self, ax, cy, ay, cx);
        let w = cross(self, bx, ay, by, ax);
        let any = |l: &mut Self, p: u8| {
            let a = l.s.m.cmp(c, p, u, fzero);
            let b = l.s.m.cmp(c, p, v, fzero);
            let d = l.s.m.cmp(c, p, w, fzero);
            let a = l.s.m.bin(c, Bin::Or, a, b);
            l.s.m.bin(c, Bin::Or, a, d)
        };
        let behind = any(self, pred::OLT);
        let before = any(self, pred::OGT);
        let outside = self.s.m.bin(c, Bin::And, behind, before);
        let inside = self.s.m.bin(c, Bin::Xor, outside, on);
        let det = self.s.m.bin(c, Bin::Add, v, w);
        let det = self.s.m.bin(c, Bin::Add, u, det);
        let t = self.s.m.bin(c, Bin::Mul, u, az);
        let t2 = self.s.m.bin(c, Bin::Mul, v, bz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        let t2 = self.s.m.bin(c, Bin::Mul, w, cz);
        let t = self.s.m.bin(c, Bin::Add, t, t2);
        // The distance is not negative: the numerator has the
        // denominator's sign (or is 0). Ordered compares: a denominator
        // of 0 or a NaN is a miss.
        let front = self.s.m.cmp(c, pred::OGT, det, fzero);
        let front_ahead = self.s.m.cmp(c, pred::OGE, t, fzero);
        let front = self.s.m.bin(c, Bin::And, front, front_ahead);
        let back = self.s.m.cmp(c, pred::OLT, det, fzero);
        let back_ahead = self.s.m.cmp(c, pred::OLE, t, fzero);
        let back = self.s.m.bin(c, Bin::And, back, back_ahead);
        let ahead = self.s.m.bin(c, Bin::Or, front, back);
        let hit = self.s.m.bin(c, Bin::And, inside, ahead);
        let miss = bvh::MISS.map(|f| self.s.m.f32(f.to_bits()));
        let out = [t, det, v, w];
        std::array::from_fn(|n| {
            let f = self.s.m.select(c, hit, out[n], miss[n]);
            self.as_int(f)
        })
    }
}
