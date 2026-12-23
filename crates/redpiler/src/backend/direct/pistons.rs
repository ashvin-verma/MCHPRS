//! Pistons in the direct backend (PARITY.md, section 5).
//!
//! The backend keeps a copy of the blocks around the pistons and runs the interpreted piston
//! code (`mchprs_redstone::piston`) on it, with the backend itself as the world: blocks that
//! are nodes read as their node's current state, a piston's power comes from its node's
//! inputs, and block updates reach only the pistons (the graph handles everything else).
//!
//! Every redstone tick runs as two game ticks, like `mchprs_redstone::tick_world`: scheduled
//! ticks, then block events (piston actions), then blocks in motion. A piston update that the
//! graph causes is handled right after the node's tick or update that caused it.
//!
//! **Actuator pistons** (`crate::pistons::Tier::Actuator`) cannot change the graph; they react
//! when their power changes.
//!
//! **Dynamic pistons** edit the graph. When a piston changes a block that can change (in
//! `PistonPlan::mutable`):
//! * a node at that position is removed (a moved or destroyed component), and a node is
//!   inserted for the new block if it is one (a block landing);
//! * every node whose input search read the position searches again, and its links are
//!   replaced at once. Nodes only react to that (`update_node`) when the piston code gives
//!   their position a block update, as in the interpreted engine (a component whose power
//!   changed without an update does not notice);
//! * pistons get block updates from the piston code and, through update links, from the
//!   nodes whose state changes update the piston's position in the interpreted engine
//!   (levers, buttons, torches, diodes, observers, dust). Quasi-connectivity and BUDs
//!   follow: a piston's power includes the block above, but it only looks when updated.
//! * work caused in an odd game tick is scheduled in odd game ticks.

use super::node::{ForwardLink, ForwardLinks, Node, NodeId, NodeInput, NodeType, NonMaxU8};
use super::{get_bool_input, node_block, update, DirectBackend};
use crate::compile_graph::{LinkType, NodeType as CNodeType};
use crate::passes::{identify_block, Searcher};
use crate::pistons::PistonPlan;
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::blocks::{Block, LeverFace};
use mchprs_blocks::{BlockFace, BlockPos};
use mchprs_redstone::piston;
use mchprs_world::storage::Chunk;
use mchprs_world::{RedstoneState, TickPhase, TickPriority, World};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::smallvec;

pub struct PistonSim {
    /// Copies of the chunks the pistons can reach: a grid of `chunks_x` by `chunks_z`
    /// chunks from chunk coordinates `chunk_lo` (the piston code reads blocks a lot).
    chunks: Vec<Option<Chunk>>,
    chunk_lo: (i32, i32),
    chunks_x: i32,
    chunks_z: i32,
    /// For each block state id: whether a node of that block shows its node's state
    /// (`node_block`). Other blocks need no node lookup.
    stateful: Vec<bool>,
    /// The engine state the piston code keeps: clock, phase, block events, moving blocks.
    state: RedstoneState,
    /// Positions whose block the pistons changed since the last flush.
    dirty: FxHashSet<BlockPos>,
    /// Piston bases and their nodes.
    sites: FxHashMap<BlockPos, NodeId>,
    /// Dynamic tier only.
    dynamic: Option<Box<Dynamic>>,
}

/// A link into a node, as the dynamic tier remembers it to take it out again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InLink {
    source: NodeId,
    ty: LinkType,
    ss: u8,
}

/// The graph-editing state of the dynamic tier.
#[derive(Default)]
struct Dynamic {
    /// Positions whose block a piston can change.
    mutable: FxHashSet<BlockPos>,
    /// For each of those, the nodes whose input search reads it.
    readers: FxHashMap<BlockPos, Vec<NodeId>>,
    /// What each such node read.
    reads: FxHashMap<NodeId, Vec<BlockPos>>,
    /// The links into each node that reads a mutable position or sits on one.
    incoming: FxHashMap<NodeId, Vec<InLink>>,
    /// Removed nodes that still had a tick pending, by position. The tick stays there, as in
    /// the interpreted engine (whose ticks belong to positions): a node that lands there
    /// before it runs gets it (`redirect`).
    stale: FxHashMap<BlockPos, NodeId>,
    redirect: FxHashMap<NodeId, NodeId>,
    /// Forward links no node uses any more.
    garbage: usize,
    /// Nodes whose power through dust changed: the dust's own updates reach them.
    via_dust: Vec<NodeId>,
}

impl PistonSim {
    /// Whether piston actions or moves are under way.
    pub fn busy(&self) -> bool {
        !self.state.block_events.is_empty() || !self.state.moving_blocks.is_empty()
    }

    fn chunk_index(&self, cx: i32, cz: i32) -> Option<usize> {
        let (x, z) = (cx - self.chunk_lo.0, cz - self.chunk_lo.1);
        if x < 0 || z < 0 || x >= self.chunks_x || z >= self.chunks_z {
            return None;
        }
        Some((x * self.chunks_z + z) as usize)
    }

    fn chunk_at(&self, cx: i32, cz: i32) -> Option<&Chunk> {
        self.chunks[self.chunk_index(cx, cz)?].as_ref()
    }

    fn chunk_at_mut(&mut self, cx: i32, cz: i32) -> Option<&mut Chunk> {
        let i = self.chunk_index(cx, cz)?;
        self.chunks[i].as_mut()
    }

    fn chunk(&self, pos: BlockPos) -> Option<&Chunk> {
        self.chunk_at(pos.x.div_euclid(16), pos.z.div_euclid(16))
    }

    fn chunk_mut(&mut self, pos: BlockPos) -> Option<&mut Chunk> {
        self.chunk_at_mut(pos.x.div_euclid(16), pos.z.div_euclid(16))
    }
}

/// Block state ids are below 2^15 (chunk sections store them as `i16`).
const MAX_STATE_IDS: u32 = 1 << 15;

fn stateful_ids() -> Vec<bool> {
    (0..MAX_STATE_IDS)
        .map(|id| {
            let mut block = Block::from_id(id);
            crate::block_powered_mut(&mut block).is_some()
                || matches!(
                    block,
                    Block::IronTrapdoor { .. } | Block::RedstoneWire(_) | Block::Repeater(_)
                )
        })
        .collect()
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
    // The dynamic tier searches inputs again at run time, following dust anywhere.
    let (lo, hi) = if plan.dynamic {
        (lo, hi)
    } else {
        let (reach_lo, reach_hi) = plan.reach_box().unwrap();
        (reach_lo.max(lo), reach_hi.min(hi))
    };
    let chunk_lo = (lo.x.div_euclid(16), lo.z.div_euclid(16));
    let chunks_x = hi.x.div_euclid(16) - chunk_lo.0 + 1;
    let chunks_z = hi.z.div_euclid(16) - chunk_lo.1 + 1;
    let mut chunks = Vec::with_capacity((chunks_x * chunks_z) as usize);
    for cx in chunk_lo.0..chunk_lo.0 + chunks_x {
        for cz in chunk_lo.1..chunk_lo.1 + chunks_z {
            chunks.push(world.get_chunk(cx, cz).cloned());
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
        node.ty = NodeType::Piston {
            by_input: !plan.dynamic,
        };
        node.powered = get_bool_input(node);
        node.pending_tick = false;
        sites.insert(site.pos, node_id);
    }
    backend.sim = Some(Box::new(PistonSim {
        chunks,
        chunk_lo,
        chunks_x,
        chunks_z,
        stateful: stateful_ids(),
        state,
        dirty: FxHashSet::default(),
        sites,
        dynamic: None,
    }));
    for &pos in &world_state.odd_ticks {
        if let Some(&node) = backend.pos_map.get(&pos) {
            backend.scheduler.make_odd(node);
        }
    }
    if plan.dynamic {
        backend.load_dynamic(plan.mutable);
    }
}

/// The positions that get a block update when the node of `block` at `pos` changes state in
/// the interpreted engine (`mchprs_redstone`): what it updates when it turns on or off.
fn update_footprint(block: Block, pos: BlockPos) -> Vec<BlockPos> {
    let surrounding = |p: BlockPos, v: &mut Vec<BlockPos>| {
        for face in BlockFace::values() {
            let n = p.offset(face);
            v.extend([n, n.offset(BlockFace::Top), n.offset(BlockFace::Bottom)]);
        }
    };
    let around = |p: BlockPos, v: &mut Vec<BlockPos>| {
        v.push(p);
        v.extend(BlockFace::values().map(|f| p.offset(f)));
    };
    let mut v = Vec::new();
    match block {
        Block::Lever { face, facing, .. } | Block::StoneButton { face, facing, .. } => {
            surrounding(pos, &mut v);
            let attached = match face {
                LeverFace::Ceiling => pos.offset(BlockFace::Top),
                LeverFace::Floor => pos.offset(BlockFace::Bottom),
                LeverFace::Wall => pos.offset(facing.opposite().block_face()),
            };
            surrounding(attached, &mut v);
        }
        Block::RedstoneTorch { .. } | Block::RedstoneWallTorch { .. } => surrounding(pos, &mut v),
        Block::Repeater(r) => around(pos.offset(r.facing.opposite().block_face()), &mut v),
        Block::Comparator(c) => around(pos.offset(c.facing.opposite().block_face()), &mut v),
        Block::Observer { facing, .. } => {
            around(facing.opposite().offset_pos(pos, 1), &mut v);
            v.retain(|&p| p != pos);
        }
        Block::RedstoneWire(_) => {
            for dx in -2i32..=2 {
                for dy in -2i32..=2 {
                    for dz in -2i32..=2 {
                        let d = dx.abs() + dy.abs() + dz.abs();
                        if d >= 1 && d <= 2 {
                            v.push(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    v
}

/// An empty set of inputs (all of the 255 slots at 0).
fn no_inputs() -> NodeInput {
    let mut input = NodeInput { ss_counts: [0; 16] };
    input.ss_counts[0] = 255;
    input
}

fn lower_type(ty: &CNodeType) -> NodeType {
    match ty {
        CNodeType::Repeater {
            delay,
            facing_diode,
        } => NodeType::Repeater {
            delay: *delay,
            facing_diode: *facing_diode,
        },
        CNodeType::Torch => NodeType::Torch,
        CNodeType::Comparator {
            mode,
            far_input,
            facing_diode,
        } => NodeType::Comparator {
            mode: *mode,
            far_input: far_input.map(|v| NonMaxU8::new(v).unwrap()),
            facing_diode: *facing_diode,
        },
        CNodeType::Lamp => NodeType::Lamp,
        CNodeType::Button => NodeType::Button,
        CNodeType::Lever => NodeType::Lever,
        CNodeType::PressurePlate => NodeType::PressurePlate,
        CNodeType::Trapdoor => NodeType::Trapdoor,
        CNodeType::Wire => NodeType::Wire,
        CNodeType::Constant => NodeType::Constant,
        CNodeType::Observer => NodeType::Observer,
        CNodeType::Piston => NodeType::Piston { by_input: false },
        CNodeType::NoteBlock { .. } => {
            unreachable!("note blocks next to blocks pistons move are refused")
        }
    }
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
        self.update_via_dust();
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

    /// The scheduled ticks of one game tick. A piston a tick updates gets its update right
    /// after the tick.
    fn scheduled_ticks(&mut self, odd: bool) {
        let mut queues = if odd {
            self.scheduler.odd_queues_this_tick()
        } else {
            self.scheduler.queues_this_tick()
        };
        self.ticks_run += queues.len() as u64;
        self.set_phase(odd, TickPhase::ScheduledTicks);
        queues.drain_each(|node_id| {
            self.tick_node(node_id);
            if !self.piston_requests.is_empty() {
                self.handle_piston_requests();
            }
        });
        if odd {
            self.scheduler.end_odd_tick(queues);
        } else {
            self.scheduler.end_tick(queues);
        }
    }

    /// One redstone tick with pistons: two game ticks.
    pub(super) fn tick_with_pistons(&mut self) {
        let state = &mut self.sim_mut().state;
        state.clock = Some(state.clock.map_or(1, |c| c + 1));
        self.scheduled_ticks(false);
        self.piston_phases(false);
        self.scheduler.odd = true;
        self.scheduled_ticks(true);
        self.piston_phases(true);
        self.scheduler.odd = false;
        self.set_phase(false, TickPhase::Idle);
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
        if !sim.stateful.get(raw as usize).copied().unwrap_or(false) {
            return raw;
        }
        match self.node_at(pos) {
            Some(id) if !sim.sites.contains_key(&pos) => {
                node_block(&self.nodes[id], Block::from_id(raw)).get_id()
            }
            _ => raw,
        }
    }

    fn set_block_raw(&mut self, pos: BlockPos, block: u32) -> bool {
        let dynamic = self
            .sim()
            .dynamic
            .as_ref()
            .is_some_and(|d| d.mutable.contains(&pos));
        if !dynamic
            && let Some(id) = self.node_at(pos)
            && !self.sim().sites.contains_key(&pos)
        {
            panic!(
                "a piston changed the compiled block at {} ({:?})",
                pos, self.nodes[id].ty
            );
        }
        let sim = self.sim_mut();
        let Some(chunk) = sim.chunk_mut(pos) else {
            return false;
        };
        if pos.y < 0 || pos.y >= chunk.sections.len() as i32 * 16 {
            return false;
        }
        let (x, y, z) = local(pos);
        let old = chunk.get_block(x, y, z);
        let changed = chunk.set_block(x, y, z, block);
        if changed {
            sim.dirty.insert(pos);
            if dynamic {
                self.edit_graph(pos, Block::from_id(old), Block::from_id(block));
            }
        }
        changed
    }

    fn delete_block_entity(&mut self, pos: BlockPos) {
        if let Some(c) = self.sim_mut().chunk_mut(pos) {
            c.delete_block_entity(local_pos(pos));
        }
    }

    fn get_block_entity(&self, pos: BlockPos) -> Option<&BlockEntity> {
        self.sim().chunk(pos)?.get_block_entity(local_pos(pos))
    }

    fn set_block_entity(&mut self, pos: BlockPos, block_entity: BlockEntity) {
        if let Some(c) = self.sim_mut().chunk_mut(pos) {
            c.set_block_entity(local_pos(pos), block_entity);
        }
    }

    fn get_chunk(&self, x: i32, z: i32) -> Option<&Chunk> {
        self.sim().chunk_at(x, z)
    }

    fn get_chunk_mut(&mut self, x: i32, z: i32) -> Option<&mut Chunk> {
        self.sim_mut().chunk_at_mut(x, z)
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

    fn handles_update(&mut self, pos: BlockPos) -> bool {
        self.update_via_dust();
        if self.sim().sites.contains_key(&pos) {
            return false;
        }
        // Dynamic tier: a component the piston code updates reacts at once, as in the
        // interpreted engine (actuator pistons never update components).
        if self.sim().dynamic.is_some()
            && let Some(id) = self.node_at(pos)
        {
            update::update_node(
                &mut self.scheduler,
                &mut self.events,
                &mut self.piston_requests,
                &mut self.nodes,
                &self.forward_links,
                id,
            );
            if !self.piston_requests.is_empty() {
                self.handle_piston_requests();
            }
        }
        true
    }

    fn piston_power(&self, pos: BlockPos) -> Option<bool> {
        let id = *self.sim().sites.get(&pos)?;
        Some(get_bool_input(&self.nodes[id]))
    }
}

/// The dynamic tier: graph edits.
impl DirectBackend {
    fn dynamic_mut(&mut self) -> Option<&mut Dynamic> {
        self.sim.as_deref_mut()?.dynamic.as_deref_mut()
    }

    /// Dynamic tier setup: which nodes read which mutable positions, the links into them,
    /// and the update links to the pistons.
    fn load_dynamic(&mut self, mutable: FxHashSet<BlockPos>) {
        let mut dynm = Box::new(Dynamic {
            mutable,
            ..Default::default()
        });
        for i in 0..self.nodes.len() {
            let id = self.nodes.get(i);
            let Some(&(pos, block)) = self.blocks[i].first() else {
                continue;
            };
            let (links, reads) = self.search(&dynm.mutable, pos, block);
            if reads.is_empty() && !dynm.mutable.contains(&pos) {
                continue;
            }
            dynm.incoming.insert(id, links);
            set_reads(&mut dynm, id, reads);
        }
        for i in 0..self.nodes.len() {
            let id = self.nodes.get(i);
            self.add_update_links(&mut dynm, id);
        }
        self.sim_mut().dynamic = Some(dynm);
    }

    /// Searches the inputs of the node of `block` at `pos` in the current blocks: the links
    /// into it, and the mutable positions the search read.
    fn search(
        &self,
        watch: &FxHashSet<BlockPos>,
        pos: BlockPos,
        block: Block,
    ) -> (Vec<InLink>, Vec<BlockPos>) {
        let mut searcher = Searcher::new(self, Some(watch));
        searcher.search_node(pos, block);
        let links = searcher
            .links
            .iter()
            .filter_map(|found| {
                let source = *self.pos_map.get(&found.source)?;
                if matches!(
                    self.nodes[source].ty,
                    NodeType::Piston { .. } | NodeType::Removed
                ) {
                    return None;
                }
                // The clamp-weights pass drops these at compile time.
                if found.link.ty != LinkType::Observe && found.link.ss >= 15 {
                    return None;
                }
                Some(InLink {
                    source,
                    ty: found.link.ty,
                    ss: found.link.ss,
                })
            })
            .collect();
        let mut reads = searcher.reads;
        reads.sort_by_key(|p| (p.x, p.y, p.z));
        reads.dedup();
        (links, reads)
    }

    /// A piston changed the block at the mutable position `pos` to `block`.
    fn edit_graph(&mut self, pos: BlockPos, old_block: Block, block: Block) {
        let old_node = self
            .node_at(pos)
            .filter(|_| !self.sim().sites.contains_key(&pos));
        let new_node = identify_block(block, pos, &*self);
        // Most changes swap one inert block for another (air, a block in motion, a piston
        // head, stone): input searches only see whether such a block is solid, lets dust
        // climb past it, or is read by comparators.
        if old_node.is_none()
            && new_node.is_none()
            && identify_block(old_block, pos, &*self).is_none()
            && search_signature(old_block).is_some()
            && search_signature(old_block) == search_signature(block)
        {
            return;
        }
        let mut dynm = self.sim_mut().dynamic.take().unwrap();
        if let Some(old) = old_node {
            self.remove_node(&mut dynm, old, pos);
        }
        let inserted =
            new_node.map(|(ty, state)| self.insert_node(&mut dynm, pos, block, &ty, state));
        let readers = dynm.readers.get(&pos).cloned().unwrap_or_default();
        for t in readers {
            if !matches!(self.nodes[t].ty, NodeType::Removed) && Some(t) != inserted {
                self.recompute(&mut dynm, t);
            }
        }
        if let Some(id) = inserted {
            self.recompute(&mut dynm, id);
            self.add_update_links(&mut dynm, id);
        }
        self.sim_mut().dynamic = Some(dynm);
        self.compact_links();
    }

    fn remove_node(&mut self, dynm: &mut Dynamic, id: NodeId, pos: BlockPos) {
        for link in dynm.incoming.remove(&id).unwrap_or_default() {
            self.remove_forward(dynm, link.source, id, link.ty, link.ss);
        }
        set_reads(dynm, id, Vec::new());
        let node = &mut self.nodes[id];
        if node.pending_tick {
            dynm.stale.insert(pos, id);
        }
        dynm.garbage += node.fwd_link_range.len();
        // The output power stays: the readers take this node's links out with it.
        node.ty = NodeType::Removed;
        node.fwd_link_range = Default::default();
        node.tail_links = 0;
        node.changed = false;
        self.pos_map.remove(&pos);
    }

    fn insert_node(
        &mut self,
        dynm: &mut Dynamic,
        pos: BlockPos,
        block: Block,
        ty: &CNodeType,
        state: crate::compile_graph::NodeState,
    ) -> NodeId {
        let id = self.nodes.push(Node {
            ty: lower_type(ty),
            default_inputs: no_inputs(),
            side_inputs: no_inputs(),
            fwd_link_range: Default::default(),
            tail_links: 0,
            is_io: ty.is_normally_input() || ty.is_normally_output(),
            powered: state.powered,
            locked: state.repeater_locked,
            output_power: state.output_strength,
            changed: true,
            pending_tick: false,
        });
        self.blocks.push(smallvec![(pos, block)]);
        self.pos_map.insert(pos, id);
        if let Some(old) = dynm.stale.remove(&pos) {
            dynm.redirect.insert(old, id);
            self.nodes[id].pending_tick = true;
        }
        id
    }

    /// Searches the inputs of `t` again and replaces its links.
    fn recompute(&mut self, dynm: &mut Dynamic, t: NodeId) {
        let old_links = dynm.incoming.remove(&t).unwrap_or_default();
        let old_inputs = (self.nodes[t].default_inputs, self.nodes[t].side_inputs);
        for &link in &old_links {
            if link.ty != LinkType::Observe {
                let ss = self.nodes[link.source].output_power.saturating_sub(link.ss);
                let input = input_mut(&mut self.nodes[t], link.ty);
                input.ss_counts[ss as usize] -= 1;
                input.ss_counts[0] += 1;
            }
            self.remove_forward(dynm, link.source, t, link.ty, link.ss);
        }
        let (pos, block) = self.blocks[t.index()][0];
        let (links, reads) = self.search(&dynm.mutable, pos, block);
        for link in &links {
            if link.ty != LinkType::Observe {
                let ss = self.nodes[link.source].output_power.saturating_sub(link.ss);
                let input = input_mut(&mut self.nodes[t], link.ty);
                assert!(input.ss_counts[0] > 0, "too many inputs at {}", pos);
                input.ss_counts[0] -= 1;
                input.ss_counts[ss as usize] += 1;
            }
            self.add_forward(dynm, link.source, t, link.ty, link.ss);
        }
        // In the interpreted engine, dust whose power changes updates the blocks around it,
        // so a node whose power through dust changed reacts after the step's next update.
        let inputs = (self.nodes[t].default_inputs, self.nodes[t].side_inputs);
        if inputs != old_inputs && !dynm.via_dust.contains(&t) {
            let differs = |a: &[InLink], b: &[InLink]| a.iter().any(|l| l.ss > 0 && !b.contains(l));
            if differs(&old_links, &links) || differs(&links, &old_links) {
                dynm.via_dust.push(t);
            }
        }
        dynm.incoming.insert(t, links);
        set_reads(dynm, t, reads);
        // A diode's tick priority and a comparator's far input depend on nearby blocks.
        if matches!(
            self.nodes[t].ty,
            NodeType::Comparator { .. } | NodeType::Repeater { .. }
        ) && let Some((ty, _)) = identify_block(block, pos, &*self)
        {
            self.nodes[t].ty = lower_type(&ty);
        }
    }

    /// Replaces the forward links of `source` by `f` applied to them (and the tail length).
    fn rewrite_links(
        &mut self,
        dynm: &mut Dynamic,
        source: NodeId,
        f: impl FnOnce(&mut Vec<ForwardLink>, &mut u16),
    ) {
        let node = &self.nodes[source];
        let old = node.fwd_link_range.clone();
        let mut links = self.forward_links.get(&old).to_vec();
        let mut tail = node.tail_links;
        f(&mut links, &mut tail);
        let range = self.forward_links.extend(links);
        dynm.garbage += old.len();
        let node = &mut self.nodes[source];
        node.fwd_link_range = range;
        node.tail_links = tail;
    }

    /// Constants never change, so they keep no forward links (their power is counted in
    /// once); pistons and removed nodes give no power.
    fn keeps_forward_links(&self, source: NodeId) -> bool {
        !matches!(
            self.nodes[source].ty,
            NodeType::Constant | NodeType::Removed | NodeType::Piston { .. }
        )
    }

    fn remove_forward(
        &mut self,
        dynm: &mut Dynamic,
        source: NodeId,
        target: NodeId,
        ty: LinkType,
        ss: u8,
    ) {
        if !self.keeps_forward_links(source) {
            return;
        }
        self.rewrite_links(dynm, source, |links, tail| {
            let power = links.len() - *tail as usize;
            if ty == LinkType::Observe {
                if let Some(i) = links[power..]
                    .iter()
                    .position(|l| !l.is_update() && l.node() == target)
                {
                    links.remove(power + i);
                    *tail -= 1;
                }
            } else if let Some(i) = links[..power].iter().position(|l| {
                l.node() == target && l.side() == (ty == LinkType::Side) && l.ss() == ss
            }) {
                links.remove(i);
            }
        });
    }

    fn add_forward(
        &mut self,
        dynm: &mut Dynamic,
        source: NodeId,
        target: NodeId,
        ty: LinkType,
        ss: u8,
    ) {
        if !self.keeps_forward_links(source) {
            return;
        }
        self.rewrite_links(dynm, source, |links, tail| {
            if ty == LinkType::Observe {
                links.push(ForwardLink::observe(target));
                *tail += 1;
            } else {
                let power = links.len() - *tail as usize;
                links.insert(power, ForwardLink::new(target, ty == LinkType::Side, ss));
            }
        });
    }

    /// Update links from `id` to the pistons its state changes update.
    fn add_update_links(&mut self, dynm: &mut Dynamic, id: NodeId) {
        let Some(&(pos, block)) = self.blocks[id.index()].first() else {
            return;
        };
        if matches!(self.nodes[id].ty, NodeType::Removed | NodeType::Constant) {
            return;
        }
        let mut pistons: Vec<NodeId> = update_footprint(block, pos)
            .into_iter()
            .filter_map(|p| self.sim().sites.get(&p).copied())
            .collect();
        pistons.sort_by_key(|n| n.index());
        pistons.dedup();
        for piston in pistons {
            self.rewrite_links(dynm, id, |links, tail| {
                links.push(ForwardLink::update(piston));
                *tail += 1;
            });
        }
    }

    /// Reclaims the forward links no node uses once they are most of them.
    fn compact_links(&mut self) {
        let garbage = self.dynamic_mut().map_or(0, |d| d.garbage);
        if garbage < 4096 || garbage * 2 < self.forward_links.len() {
            return;
        }
        let mut fresh = ForwardLinks::default();
        for node in self.nodes.inner_mut() {
            let links = self.forward_links.get(&node.fwd_link_range).to_vec();
            node.fwd_link_range = fresh.extend(links);
        }
        self.forward_links = fresh;
        self.dynamic_mut().unwrap().garbage = 0;
    }

    /// Lets the nodes whose power through dust changed react (see `recompute`).
    fn update_via_dust(&mut self) {
        let Some(dynm) = self.dynamic_mut() else {
            return;
        };
        if dynm.via_dust.is_empty() {
            return;
        }
        let list = std::mem::take(&mut dynm.via_dust);
        for id in list {
            if matches!(self.nodes[id].ty, NodeType::Removed) {
                continue;
            }
            update::update_node(
                &mut self.scheduler,
                &mut self.events,
                &mut self.piston_requests,
                &mut self.nodes,
                &self.forward_links,
                id,
            );
        }
    }

    /// The tick of a removed node: it belongs to the position, so a node that landed there
    /// since gets it.
    pub(super) fn tick_removed(&mut self, id: NodeId) {
        let Some(dynm) = self.dynamic_mut() else {
            return;
        };
        dynm.stale.retain(|_, n| *n != id);
        if let Some(target) = dynm.redirect.remove(&id)
            && !matches!(self.nodes[target].ty, NodeType::Removed)
        {
            self.tick_node(target);
        }
    }
}

/// What the input search sees of a block that is not a component (`None` for blocks it
/// looks at more closely: components, dust and blocks dust connects to).
fn search_signature(block: Block) -> Option<(bool, bool, bool, bool)> {
    let special = matches!(
        block,
        Block::RedstoneWire(_)
            | Block::Observer { .. }
            | Block::Piston { .. }
            | Block::StickyPiston { .. }
            | Block::RedstoneBlock { .. }
            | Block::Target { .. }
    ) || block.clone().get_pressure_plate_powered().is_some();
    if special {
        return None;
    }
    Some((
        block.is_solid(),
        block.is_transparent(),
        block.is_cube(),
        mchprs_redstone::comparator::has_override(block),
    ))
}

fn input_mut(node: &mut Node, ty: LinkType) -> &mut NodeInput {
    if ty == LinkType::Side {
        &mut node.side_inputs
    } else {
        &mut node.default_inputs
    }
}

/// Records what `id`'s search read (replacing what it read before).
fn set_reads(dynm: &mut Dynamic, id: NodeId, reads: Vec<BlockPos>) {
    if let Some(old) = dynm.reads.remove(&id) {
        for p in old {
            if let Some(v) = dynm.readers.get_mut(&p) {
                v.retain(|&n| n != id);
            }
        }
    }
    for &p in &reads {
        dynm.readers.entry(p).or_default().push(id);
    }
    if !reads.is_empty() {
        dynm.reads.insert(id, reads);
    }
}
