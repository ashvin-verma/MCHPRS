//! Pistons in the direct backend (PARITY.md, section 5).
//!
//! The backend keeps a copy of the blocks around the pistons and runs the interpreted piston
//! code (`mchprs_redstone::piston`) on it, with the backend itself as the world: blocks that
//! are nodes read as their node's current state, a piston's power comes from its node's
//! inputs, and block updates reach only the pistons (the graph handles everything else).
//!
//! Every redstone tick runs as two game ticks, like `mchprs_redstone::tick_world`: scheduled
//! ticks, then block events (piston actions), then blocks in motion. A piston update that the
//! graph causes during the scheduled ticks is handled at the end of that phase; the piston
//! checks its power again when its action runs, so only the last state of the phase matters.

use super::node::{NodeId, NodeType};
use super::{get_bool_input, node_block, DirectBackend};
use crate::pistons::PistonPlan;
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::blocks::Block;
use mchprs_blocks::BlockPos;
use mchprs_redstone::piston;
use mchprs_world::storage::Chunk;
use mchprs_world::{RedstoneState, TickPhase, TickPriority, World};
use rustc_hash::{FxHashMap, FxHashSet};

pub struct PistonSim {
    /// Copies of the chunks the pistons can reach, by chunk coordinates.
    chunks: FxHashMap<(i32, i32), Chunk>,
    /// The engine state the piston code keeps: clock, phase, block events, moving blocks.
    state: RedstoneState,
    /// Positions whose block the pistons changed since the last flush.
    dirty: FxHashSet<BlockPos>,
    /// Piston bases and their nodes.
    sites: FxHashMap<BlockPos, NodeId>,
}

impl PistonSim {
    /// Whether piston actions or moves are under way.
    pub fn busy(&self) -> bool {
        !self.state.block_events.is_empty() || !self.state.moving_blocks.is_empty()
    }

    fn chunk(&self, pos: BlockPos) -> Option<&Chunk> {
        self.chunks
            .get(&(pos.x.div_euclid(16), pos.z.div_euclid(16)))
    }
}

fn local(pos: BlockPos) -> (u32, u32, u32) {
    ((pos.x & 0xF) as u32, pos.y as u32, (pos.z & 0xF) as u32)
}

fn local_pos(pos: BlockPos) -> BlockPos {
    BlockPos::new(pos.x & 0xF, pos.y, pos.z & 0xF)
}

/// Sets up the pistons of `plan` after the backend compiled the graph.
pub fn load<W: World>(
    backend: &mut DirectBackend,
    world: &W,
    bounds: (BlockPos, BlockPos),
    plan: PistonPlan,
) {
    let lo = bounds.0.min(bounds.1);
    let hi = bounds.0.max(bounds.1);
    let (reach_lo, reach_hi) = plan.reach_box().unwrap();
    let (lo, hi) = (reach_lo.max(lo), reach_hi.min(hi));
    let mut chunks = FxHashMap::default();
    for cx in lo.x.div_euclid(16)..=hi.x.div_euclid(16) {
        for cz in lo.z.div_euclid(16)..=hi.z.div_euclid(16) {
            if let Some(chunk) = world.get_chunk(cx, cz) {
                chunks.insert((cx, cz), chunk.clone());
            }
        }
    }
    let world_state = world
        .redstone_state()
        .expect("pistons need a world with engine state");
    let state = RedstoneState {
        parity: world_state.parity,
        clock: world_state.clock,
        ..Default::default()
    };
    let mut sites = FxHashMap::default();
    for site in &plan.sites {
        let node_id = backend.pos_map[&site.pos];
        let node = &mut backend.nodes[node_id];
        node.ty = NodeType::Piston { by_input: true };
        node.powered = get_bool_input(node);
        node.pending_tick = false;
        sites.insert(site.pos, node_id);
    }
    backend.sim = Some(Box::new(PistonSim {
        chunks,
        state,
        dirty: FxHashSet::default(),
        sites,
    }));
}

impl DirectBackend {
    fn sim(&self) -> &PistonSim {
        self.sim.as_deref().expect("no pistons loaded")
    }

    fn sim_mut(&mut self) -> &mut PistonSim {
        self.sim.as_deref_mut().expect("no pistons loaded")
    }

    fn set_phase(&mut self, odd: bool, phase: TickPhase) {
        let state = &mut self.sim_mut().state;
        state.odd_half = odd;
        state.phase = phase;
    }

    /// Gives the pistons that were updated their block update, in the order they were
    /// updated.
    fn handle_piston_requests(&mut self) {
        let mut i = 0;
        while i < self.piston_requests.len() {
            let node_id = self.piston_requests[i];
            i += 1;
            self.nodes[node_id].pending_tick = false;
            let pos = self.blocks[node_id.index()][0].0;
            piston::on_neighbor_update(self, pos);
        }
        self.piston_requests.clear();
    }

    /// Piston updates caused by a player (between ticks).
    pub(super) fn handle_idle_piston_requests(&mut self) {
        if self.sim.is_some() && !self.piston_requests.is_empty() {
            self.set_phase(false, TickPhase::Idle);
            self.handle_piston_requests();
        }
    }

    /// The block-event and moving-block phases of one game tick, after its scheduled ticks.
    fn piston_phases(&mut self, odd: bool) {
        if self.piston_requests.is_empty() && !self.sim().busy() {
            return;
        }
        self.set_phase(odd, TickPhase::ScheduledTicks);
        self.handle_piston_requests();
        self.set_phase(odd, TickPhase::BlockEvents);
        loop {
            piston::run_block_events(self);
            self.handle_piston_requests();
            if self.sim().state.block_events.is_empty() {
                break;
            }
        }
        self.set_phase(odd, TickPhase::MovingBlocks);
        piston::advance_moving_blocks(self);
        self.handle_piston_requests();
        self.set_phase(false, TickPhase::Idle);
    }

    /// One redstone tick with pistons: two game ticks.
    pub(super) fn tick_with_pistons(&mut self) {
        let state = &mut self.sim_mut().state;
        state.clock = Some(state.clock.map_or(1, |c| c + 1));

        let mut queues = self.scheduler.queues_this_tick();
        queues.drain_each(|node_id| {
            self.tick_node(node_id);
        });
        self.scheduler.end_tick(queues);
        self.piston_phases(false);
        self.piston_phases(true);
    }

    /// Writes the blocks the pistons changed into the world.
    pub(super) fn flush_pistons<W: World>(&mut self, world: &mut W) {
        let Some(sim) = self.sim.as_deref_mut() else {
            return;
        };
        if sim.dirty.is_empty() {
            return;
        }
        let mut dirty: Vec<BlockPos> = sim.dirty.drain().collect();
        dirty.sort_by_key(|p| (p.x, p.y, p.z));
        for pos in dirty {
            let block = sim.chunk(pos).map_or(0, |c| {
                let (x, y, z) = local(pos);
                c.get_block(x, y, z)
            });
            world.set_block(pos, Block::from_id(block));
        }
    }

    /// Hands the pistons back to the world: blocks, actions and moves under way, the clock.
    pub(super) fn reset_pistons<W: World>(&mut self, world: &mut W) {
        if self.sim.is_none() {
            return;
        }
        self.flush_pistons(world);
        let sim = self.sim.take().unwrap();
        self.piston_requests.clear();
        if let Some(state) = world.redstone_state_mut() {
            state.clock = sim.state.clock;
            state.block_events.extend(sim.state.block_events);
            state.moving_blocks.extend(sim.state.moving_blocks);
            state.phase = TickPhase::Idle;
            state.odd_half = false;
        }
    }

    fn node_at(&self, pos: BlockPos) -> Option<NodeId> {
        self.pos_map.get(&pos).copied()
    }
}

/// The backend is the world the piston code runs on.
impl World for DirectBackend {
    fn get_block_raw(&self, pos: BlockPos) -> u32 {
        let sim = self.sim();
        let raw = sim.chunk(pos).map_or(0, |c| {
            let (x, y, z) = local(pos);
            c.get_block(x, y, z)
        });
        match self.node_at(pos) {
            Some(id) if !sim.sites.contains_key(&pos) => {
                node_block(&self.nodes[id], Block::from_id(raw)).get_id()
            }
            _ => raw,
        }
    }

    fn set_block_raw(&mut self, pos: BlockPos, block: u32) -> bool {
        if let Some(id) = self.node_at(pos)
            && !self.sim().sites.contains_key(&pos)
        {
            panic!(
                "a piston changed the compiled block at {} ({:?})",
                pos, self.nodes[id].ty
            );
        }
        let sim = self.sim_mut();
        let Some(chunk) = sim
            .chunks
            .get_mut(&(pos.x.div_euclid(16), pos.z.div_euclid(16)))
        else {
            return false;
        };
        if pos.y < 0 || pos.y >= chunk.sections.len() as i32 * 16 {
            return false;
        }
        let (x, y, z) = local(pos);
        let changed = chunk.set_block(x, y, z, block);
        if changed {
            sim.dirty.insert(pos);
        }
        changed
    }

    fn delete_block_entity(&mut self, pos: BlockPos) {
        let sim = self.sim_mut();
        if let Some(c) = sim
            .chunks
            .get_mut(&(pos.x.div_euclid(16), pos.z.div_euclid(16)))
        {
            c.delete_block_entity(local_pos(pos));
        }
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<&BlockEntity> {
        self.sim().chunk(pos)?.get_block_entity(local_pos(pos))
    }

    fn set_block_entity(&mut self, pos: BlockPos, block_entity: BlockEntity) {
        let sim = self.sim_mut();
        if let Some(c) = sim
            .chunks
            .get_mut(&(pos.x.div_euclid(16), pos.z.div_euclid(16)))
        {
            c.set_block_entity(local_pos(pos), block_entity);
        }
    }

    fn get_chunk(&self, x: i32, z: i32) -> Option<&Chunk> {
        self.sim().chunks.get(&(x, z))
    }

    fn get_chunk_mut(&mut self, x: i32, z: i32) -> Option<&mut Chunk> {
        self.sim_mut().chunks.get_mut(&(x, z))
    }

    fn schedule_tick(&mut self, pos: BlockPos, delay: u32, priority: TickPriority) {
        if let Some(id) = self.node_at(pos) {
            let node = &mut self.nodes[id];
            super::schedule_tick(&mut self.scheduler, id, node, delay as usize, priority);
        }
    }

    fn pending_tick_at(&mut self, pos: BlockPos) -> bool {
        self.node_at(pos)
            .is_some_and(|id| self.nodes[id].pending_tick)
    }

    fn redstone_state(&self) -> Option<&RedstoneState> {
        Some(&self.sim().state)
    }

    fn redstone_state_mut(&mut self) -> Option<&mut RedstoneState> {
        Some(&mut self.sim_mut().state)
    }

    fn handles_update(&self, pos: BlockPos) -> bool {
        !self.sim().sites.contains_key(&pos)
    }

    fn piston_power(&self, pos: BlockPos) -> Option<bool> {
        let id = *self.sim().sites.get(&pos)?;
        Some(get_bool_input(&self.nodes[id]))
    }
}
