//! Race detection for sign-off.
//!
//! Scheduled ticks that fall in the same game tick with the same priority run in the order they
//! were scheduled, and that order comes from block-update order, which MCHPRS does not
//! reproduce exactly (PARITY.md, section B). A circuit is only trustworthy if the order of such
//! a group does not matter. With `RedstoneState::check_races` on, `tick_world` runs every group
//! of two or more such ticks twice, on copy-on-write views of the world: once in scheduling
//! order and once reversed. Reversing flips the relative order of every pair. If the two
//! results differ (blocks, block entities, the pending ticks as a multiset, piston actions or
//! blocks in motion), the group is recorded as a [`Race`]. The scheduling-order result is then
//! kept, so checking never changes behaviour.

use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::BlockPos;
use mchprs_world::storage::Chunk;
use mchprs_world::{Race, RedstoneState, TickEntry, TickPriority, World};
use rustc_hash::FxHashMap;

/// A world that reads through to `base` and keeps its own writes.
struct Overlay<'a, W: World> {
    base: &'a W,
    blocks: FxHashMap<BlockPos, u32>,
    entities: FxHashMap<BlockPos, Option<BlockEntity>>,
    ticks: Vec<TickEntry>,
    state: RedstoneState,
}

impl<'a, W: World> Overlay<'a, W> {
    fn new(base: &'a W, ticks: Vec<TickEntry>, state: RedstoneState) -> Self {
        Overlay {
            base,
            blocks: FxHashMap::default(),
            entities: FxHashMap::default(),
            ticks,
            state,
        }
    }
}

impl<W: World> World for Overlay<'static, W> {
    fn get_block_raw(&self, pos: BlockPos) -> u32 {
        match self.blocks.get(&pos) {
            Some(&id) => id,
            None => self.base.get_block_raw(pos),
        }
    }
    fn set_block_raw(&mut self, pos: BlockPos, block: u32) -> bool {
        let changed = self.get_block_raw(pos) != block;
        self.blocks.insert(pos, block);
        changed
    }
    fn delete_block_entity(&mut self, pos: BlockPos) {
        self.entities.insert(pos, None);
    }
    fn get_block_entity(&self, pos: BlockPos) -> Option<&BlockEntity> {
        match self.entities.get(&pos) {
            Some(e) => e.as_ref(),
            None => self.base.get_block_entity(pos),
        }
    }
    fn set_block_entity(&mut self, pos: BlockPos, block_entity: BlockEntity) {
        self.entities.insert(pos, Some(block_entity));
    }
    fn get_chunk(&self, x: i32, z: i32) -> Option<&Chunk> {
        self.base.get_chunk(x, z)
    }
    fn get_chunk_mut(&mut self, _x: i32, _z: i32) -> Option<&mut Chunk> {
        panic!("race check: the redstone engine does not write chunks directly")
    }
    fn schedule_tick(&mut self, pos: BlockPos, delay: u32, priority: TickPriority) {
        self.ticks.push(TickEntry {
            pos,
            ticks_left: delay,
            tick_priority: priority,
        });
    }
    fn pending_tick_at(&mut self, pos: BlockPos) -> bool {
        self.ticks.iter().any(|e| e.pos == pos)
    }
    fn redstone_state(&self) -> Option<&RedstoneState> {
        Some(&self.state)
    }
    fn redstone_state_mut(&mut self) -> Option<&mut RedstoneState> {
        Some(&mut self.state)
    }
    fn tick_entries_mut(&mut self) -> Option<&mut Vec<TickEntry>> {
        Some(&mut self.ticks)
    }
}

/// Runs the group in the given order. Each entry leaves the pending list only when it runs, as
/// in a normal tick, so members still waiting count as pending.
fn run<W: World>(overlay: &mut Overlay<'static, W>, group: &[TickEntry]) {
    for entry in group {
        if let Some(i) = overlay
            .ticks
            .iter()
            .position(|e| e.pos == entry.pos && e.ticks_left == 0)
        {
            overlay.ticks.remove(i);
        }
        if overlay.state.odd_half {
            overlay.state.odd_ticks.retain(|p| *p != entry.pos);
        }
        let block = overlay.get_block(entry.pos);
        crate::tick(block, overlay, entry.pos);
    }
}

fn tick_multiset(ticks: &[TickEntry]) -> Vec<(i32, i32, i32, u32, TickPriority)> {
    let mut v: Vec<_> = ticks
        .iter()
        .map(|e| (e.pos.x, e.pos.y, e.pos.z, e.ticks_left, e.tick_priority))
        .collect();
    v.sort();
    v
}

fn same_outcome<W: World>(a: &Overlay<'static, W>, b: &Overlay<'static, W>) -> bool {
    let positions = a.blocks.keys().chain(b.blocks.keys());
    if positions.into_iter().any(|&p| a.get_block_raw(p) != b.get_block_raw(p)) {
        return false;
    }
    let entities = a.entities.keys().chain(b.entities.keys());
    if entities.into_iter().any(|&p| format!("{:?}", a.get_block_entity(p)) != format!("{:?}", b.get_block_entity(p))) {
        return false;
    }
    let mut odd_a = a.state.odd_ticks.clone();
    let mut odd_b = b.state.odd_ticks.clone();
    odd_a.sort_by_key(|p| (p.x, p.y, p.z));
    odd_b.sort_by_key(|p| (p.x, p.y, p.z));
    let mut toggles_a = a.state.torch_toggles.clone();
    let mut toggles_b = b.state.torch_toggles.clone();
    toggles_a.sort_by_key(|(p, t)| (p.x, p.y, p.z, *t));
    toggles_b.sort_by_key(|(p, t)| (p.x, p.y, p.z, *t));
    tick_multiset(&a.ticks) == tick_multiset(&b.ticks)
        && a.state.block_events == b.state.block_events
        && a.state.moving_blocks == b.state.moving_blocks
        && odd_a == odd_b
        && toggles_a == toggles_b
}

/// Runs a group of due ticks (same game tick, same priority, in scheduling order; still in the
/// world's tick list) and records a race if reversing the order changes the outcome.
pub(crate) fn run_group<W: World>(world: &mut W, group: Vec<TickEntry>) {
    let ticks = world.tick_entries_mut().unwrap().clone();
    let state = world.redstone_state().unwrap().clone();
    let game_tick = state.game_tick();
    // SAFETY: `World` requires `'static`, so the overlays need a `'static` view of the base.
    // `world` is not used again until both overlays are gone (taken apart or dropped below),
    // so nothing writes to it while they read it.
    let base: &'static W = unsafe { &*(world as *const W) };
    let mut forward = Overlay::new(base, ticks.clone(), state.clone());
    let mut reversed = Overlay::new(base, ticks, state);
    run(&mut forward, &group);
    let rev: Vec<TickEntry> = group.iter().rev().cloned().collect();
    run(&mut reversed, &rev);
    let race = !same_outcome(&forward, &reversed);
    let Overlay {
        blocks,
        entities,
        ticks,
        mut state,
        ..
    } = forward;
    drop(reversed);
    // Commit the scheduling-order result.
    for (pos, id) in blocks {
        world.set_block(pos, mchprs_blocks::blocks::Block::from_id(id));
    }
    for (pos, entity) in entities {
        match entity {
            Some(e) => world.set_block_entity(pos, e),
            None => world.delete_block_entity(pos),
        }
    }
    *world.tick_entries_mut().unwrap() = ticks;
    if race {
        state.races.push(Race {
            game_tick,
            priority: group[0].tick_priority,
            positions: group.iter().map(|e| e.pos).collect(),
        });
    }
    *world.redstone_state_mut().unwrap() = state;
}
