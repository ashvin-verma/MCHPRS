//! A world for builds of hundreds of millions of blocks: read-mostly, and about 2 bytes per
//! block that is not air.
//!
//! [`SparseWorld`] is filled once, one chunk layer (16 x 1 x 16 blocks) at a time, and then
//! read. Redpiler's folded compile (`mchprs_redpiler::folded`) reads it section by section and
//! needs nothing of it afterwards, so it can be dropped as soon as the graph is built. It is no
//! world for the interpreted engine: a block can be changed, but every change is kept in a list
//! beside the layers (a lever on a pad, a cut wire), not in them.

use crate::{storage::Chunk, RedstoneState, SectionWorld, TickEntry, TickPriority, World};
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::BlockPos;
use rustc_hash::FxHashMap;

/// Layers are stored in pages of this many bytes and never cross one.
const PAGE: usize = 1 << 20;
/// Layer positions count in units of this many bytes (a `u32` then reaches 16 GB).
const UNIT: usize = 4;

/// The positions of a layer's blocks are a bitmap of 32 bytes, not a sorted list of one byte
/// each.
const BITMAP: u8 = 1;
/// Every block of the layer is the same: one palette entry for all of them.
const UNIFORM: u8 = 2;

#[derive(Clone)]
pub struct SparseWorld {
    x_size: i32,
    y_size: i32,
    z_size: i32,
    /// Block state ids; entry 0 is air.
    palette: Vec<u32>,
    /// Bytes of a palette index in a layer: 1 up to 256 entries, else 2.
    width: usize,
    pages: Vec<Box<[u8]>>,
    /// Bytes used of the last page.
    used: usize,
    /// Per chunk (x, then z) and y: 0 = air, else 1 + the layer's position in `UNIT`s.
    layers: Vec<u32>,
    block_count: u64,
    /// Blocks set one by one.
    changes: FxHashMap<BlockPos, u32>,
    comparators: FxHashMap<BlockPos, u8>,
    comparator_entities: Vec<BlockEntity>,
    entities: FxHashMap<BlockPos, BlockEntity>,
    pub to_be_ticked: Vec<TickEntry>,
    pub redstone: RedstoneState,
}

impl SparseWorld {
    /// An empty world of `x_size` x `z_size` chunks and `y_size` chunk sections, whose layers
    /// will use the block states of `palette` (entry 0 must be air).
    pub fn new(x_size: i32, y_size: i32, z_size: i32, palette: Vec<u32>) -> SparseWorld {
        assert_eq!(palette.first(), Some(&0), "palette entry 0 is air");
        assert!(palette.len() <= 1 << 16, "too many block states");
        let height = y_size as usize * 16;
        SparseWorld {
            x_size,
            y_size,
            z_size,
            width: if palette.len() <= 256 { 1 } else { 2 },
            palette,
            pages: Vec::new(),
            used: PAGE,
            layers: vec![0; x_size as usize * z_size as usize * height],
            block_count: 0,
            changes: FxHashMap::default(),
            comparators: FxHashMap::default(),
            comparator_entities: (0..16)
                .map(|output_strength| BlockEntity::Comparator { output_strength })
                .collect(),
            entities: FxHashMap::default(),
            to_be_ticked: Vec::new(),
            redstone: RedstoneState::default(),
        }
    }

    pub fn palette(&self) -> &[u32] {
        &self.palette
    }

    /// Blocks that are not air (without the ones set one by one).
    pub fn block_count(&self) -> u64 {
        self.block_count
    }

    /// Takes over the block entities of `other`.
    pub fn copy_entities(&mut self, other: &SparseWorld) {
        self.comparators = other.comparators.clone();
        self.entities = other.entities.clone();
    }

    /// Bytes allocated: (layers, table of layers, block entities).
    pub fn memory(&self) -> (usize, usize, usize) {
        let entity = std::mem::size_of::<(BlockPos, BlockEntity)>() + 1;
        (
            self.pages.len() * PAGE,
            self.layers.capacity() * 4,
            self.comparators.capacity() * 17 + self.entities.capacity() * entity,
        )
    }

    /// (chunk sections, chunk sections that hold a block).
    pub fn sections(&self) -> (usize, usize) {
        let sections = self.layers.chunks_exact(16);
        (
            sections.len(),
            sections.filter(|s| s.iter().any(|&l| l != 0)).count(),
        )
    }

    /// Fills the layer at height `y` of chunk (`cx`, `cz`). `cells` are palette indices by
    /// `z << 4 | x`. Every layer is set at most once.
    pub fn set_layer(&mut self, cx: i32, y: i32, cz: i32, cells: &[u16; 256]) {
        let count = cells.iter().filter(|&&c| c != 0).count();
        if count == 0 {
            return;
        }
        self.block_count += count as u64;
        let first = *cells.iter().find(|&&c| c != 0).unwrap();
        let uniform = cells.iter().all(|&c| c == 0 || c == first);
        let bitmap = count > 32;
        let len = 2
            + if bitmap { 32 } else { count }
            + if uniform { 1 } else { count } * self.width;
        if self.used + len > PAGE {
            self.pages.push(vec![0; PAGE].into_boxed_slice());
            self.used = 0;
        }
        let at = (self.pages.len() - 1) * (PAGE / UNIT) + self.used / UNIT;
        let slot = self.slot(cx, y, cz);
        assert_eq!(self.layers[slot], 0, "layer set twice");
        self.layers[slot] = u32::try_from(at + 1).expect("the world's layers take over 16 GB");

        let out = &mut self.pages.last_mut().unwrap()[self.used..self.used + len];
        self.used = (self.used + len).next_multiple_of(UNIT);
        out[0] = (count - 1) as u8;
        out[1] = if bitmap { BITMAP } else { 0 } | if uniform { UNIFORM } else { 0 };
        let (positions, states) = out[2..].split_at_mut(if bitmap { 32 } else { count });
        let mut n = 0;
        for (i, &c) in cells.iter().enumerate().filter(|(_, c)| **c != 0) {
            assert!((c as usize) < self.palette.len(), "not a palette index");
            if bitmap {
                positions[i / 8] |= 1 << (i % 8);
            } else {
                positions[n] = i as u8;
            }
            if n == 0 || !uniform {
                states[n * self.width..][..self.width]
                    .copy_from_slice(&c.to_le_bytes()[..self.width]);
            }
            n += 1;
        }
    }

    fn slot(&self, cx: i32, y: i32, cz: i32) -> usize {
        (cx as usize * self.z_size as usize + cz as usize) * (self.y_size as usize * 16)
            + y as usize
    }

    fn layer(&self, slot: usize) -> Option<&[u8]> {
        let at = (self.layers[slot] as usize).checked_sub(1)?;
        Some(&self.pages[at / (PAGE / UNIT)][at % (PAGE / UNIT) * UNIT..])
    }

    fn state(&self, layer: &[u8], positions: usize, n: usize) -> u32 {
        let n = if layer[1] & UNIFORM != 0 { 0 } else { n };
        let at = 2 + positions + n * self.width;
        let index = if self.width == 1 {
            layer[at] as usize
        } else {
            u16::from_le_bytes([layer[at], layer[at + 1]]) as usize
        };
        self.palette[index]
    }
}

impl World for SparseWorld {
    fn get_block_raw(&self, pos: BlockPos) -> u32 {
        if !self.changes.is_empty()
            && let Some(&id) = self.changes.get(&pos)
        {
            return id;
        }
        let (cx, cz) = (pos.x >> 4, pos.z >> 4);
        if cx < 0
            || cz < 0
            || cx >= self.x_size
            || cz >= self.z_size
            || pos.y < 0
            || pos.y >= self.y_size * 16
        {
            return 0;
        }
        let Some(layer) = self.layer(self.slot(cx, pos.y, cz)) else {
            return 0;
        };
        let i = ((pos.z & 15) << 4 | (pos.x & 15)) as usize;
        let count = layer[0] as usize + 1;
        if layer[1] & BITMAP == 0 {
            match layer[2..2 + count].binary_search(&(i as u8)) {
                Ok(n) => self.state(layer, count, n),
                Err(_) => 0,
            }
        } else {
            let bits = &layer[2..34];
            if bits[i / 8] >> (i % 8) & 1 == 0 {
                return 0;
            }
            let below = bits[i / 8] & ((1 << (i % 8)) - 1);
            let n = bits[..i / 8].iter().map(|b| b.count_ones()).sum::<u32>() + below.count_ones();
            self.state(layer, 32, n as usize)
        }
    }

    /// Meant for a few blocks: they are kept in a list of their own.
    fn set_block_raw(&mut self, pos: BlockPos, block: u32) -> bool {
        let old = self.get_block_raw(pos);
        if old != block {
            self.changes.insert(pos, block);
        }
        old != block
    }

    fn delete_block_entity(&mut self, pos: BlockPos) {
        self.comparators.remove(&pos);
        self.entities.remove(&pos);
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<&BlockEntity> {
        match self.comparators.get(&pos) {
            Some(&strength) => Some(&self.comparator_entities[strength as usize]),
            None => self.entities.get(&pos),
        }
    }

    fn set_block_entity(&mut self, pos: BlockPos, block_entity: BlockEntity) {
        self.delete_block_entity(pos);
        match block_entity {
            BlockEntity::Comparator { output_strength } if output_strength < 16 => {
                self.comparators.insert(pos, output_strength);
            }
            other => {
                self.entities.insert(pos, other);
            }
        }
    }

    /// There are no chunks here: see [`SectionWorld`].
    fn get_chunk(&self, _x: i32, _z: i32) -> Option<&Chunk> {
        None
    }

    fn get_chunk_mut(&mut self, _x: i32, _z: i32) -> Option<&mut Chunk> {
        None
    }

    fn schedule_tick(&mut self, pos: BlockPos, delay: u32, priority: TickPriority) {
        self.to_be_ticked.push(TickEntry {
            pos,
            ticks_left: delay,
            tick_priority: priority,
        });
    }

    fn pending_tick_at(&mut self, pos: BlockPos) -> bool {
        self.to_be_ticked.iter().any(|e| e.pos == pos)
    }

    fn redstone_state(&self) -> Option<&RedstoneState> {
        Some(&self.redstone)
    }

    fn redstone_state_mut(&mut self) -> Option<&mut RedstoneState> {
        Some(&mut self.redstone)
    }

    fn tick_entries_mut(&mut self) -> Option<&mut Vec<TickEntry>> {
        Some(&mut self.to_be_ticked)
    }
}

impl SectionWorld for SparseWorld {
    fn size_in_sections(&self) -> (i32, i32, i32) {
        (self.x_size, self.y_size, self.z_size)
    }

    fn read_section(&self, x: i32, y: i32, z: i32, out: &mut [u16; 4096]) -> bool {
        let base = self.slot(x, y * 16, z);
        let mut any = false;
        for (dy, out) in out.chunks_exact_mut(256).enumerate() {
            let Some(layer) = self.layer(base + dy) else {
                continue;
            };
            any = true;
            let count = layer[0] as usize + 1;
            if layer[1] & BITMAP == 0 {
                for n in 0..count {
                    out[layer[2 + n] as usize] = self.state(layer, count, n) as u16;
                }
            } else {
                let mut n = 0;
                for word in 0..4 {
                    let at = 2 + word * 8;
                    let mut bits = u64::from_le_bytes(layer[at..at + 8].try_into().unwrap());
                    while bits != 0 {
                        let i = word * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        out[i] = self.state(layer, 32, n) as u16;
                        n += 1;
                    }
                }
            }
        }
        if !self.changes.is_empty() {
            for (&pos, &id) in &self.changes {
                if (pos.x >> 4, pos.y >> 4, pos.z >> 4) == (x, y, z) {
                    out[((pos.y & 15) << 8 | (pos.z & 15) << 4 | (pos.x & 15)) as usize] =
                        id as u16;
                    any = true;
                }
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of layer reads back, block by block and as a section.
    #[test]
    fn layers_read_back() {
        for states in [3u32, 300] {
            let palette: Vec<u32> = (0..states).map(|i| i * 7).collect();
            let mut world = SparseWorld::new(3, 2, 2, palette.clone());
            let mut want = FxHashMap::default();
            let mut seed = 1u32;
            let mut rand = move || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed >> 8
            };
            for (k, y) in [0, 1, 5, 15, 16, 17, 30, 31].into_iter().enumerate() {
                for (cx, cz) in [(0, 0), (1, 1), (2, 0)] {
                    // none, sparse, dense, full; mixed and uniform
                    let fill = [0, 3, 40, 100][(k + cx as usize) % 4];
                    let uniform = y % 2 == 0;
                    let mut cells = [0u16; 256];
                    for (i, c) in cells.iter_mut().enumerate() {
                        if rand() % 100 < fill {
                            *c = if uniform { 2 } else { 1 + (rand() % (states - 1)) as u16 };
                            let (x, z) = (cx * 16 + (i & 15) as i32, cz * 16 + (i >> 4) as i32);
                            want.insert(BlockPos::new(x, y, z), palette[*c as usize]);
                        }
                    }
                    world.set_layer(cx, y, cz, &cells);
                }
            }
            assert_eq!(world.block_count(), want.len() as u64);
            let lever = BlockPos::new(20, 9, 3);
            assert!(world.set_block_raw(lever, 999));
            want.insert(lever, 999);
            for x in -1..49 {
                for y in -1..33 {
                    for z in -1..33 {
                        let pos = BlockPos::new(x, y, z);
                        assert_eq!(
                            world.get_block_raw(pos),
                            want.get(&pos).copied().unwrap_or(0),
                            "{pos}"
                        );
                    }
                }
            }
            for (sx, sy, sz) in (0..12).map(|i| (i % 3, i / 3 % 2, i / 6)) {
                let mut out = [0u16; 4096];
                let any = world.read_section(sx, sy, sz, &mut out);
                assert_eq!(any, out.iter().any(|&b| b != 0));
                for (i, &id) in out.iter().enumerate() {
                    let i = i as i32;
                    let pos =
                        BlockPos::new(sx * 16 + (i & 15), sy * 16 + (i >> 8), sz * 16 + (i >> 4 & 15));
                    assert_eq!(id as u32, world.get_block_raw(pos), "{pos}");
                }
            }
        }
    }
}
