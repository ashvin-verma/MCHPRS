//! The direct backend does not do code generation and operates on the `CompileNode` graph directly

mod compile;
mod node;
mod pistons;
mod tick;
mod update;

use super::JITBackend;
use crate::backend::direct::node::ForwardLinks;
use crate::compile_graph::CompileGraph;
use crate::task_monitor::TaskMonitor;
use crate::{block_powered_mut, CompilerOptions};
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::blocks::{Block, ComparatorMode, Instrument};
use mchprs_blocks::BlockPos;
use mchprs_redstone::TORCH_TOGGLE_WINDOW_RT;
use mchprs_redstone::{bool_to_ss, noteblock};
use mchprs_world::{Parity, TickEntry, TickPriority, World};
use node::{Node, NodeId, NodeType, Nodes};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::fmt::Write;
use std::sync::Arc;
use std::{fmt, mem};
use tracing::{debug, warn};

#[derive(Default, Clone)]
struct Queues([Vec<NodeId>; TickScheduler::NUM_PRIORITIES]);

impl Queues {
    fn len(&self) -> usize {
        self.0.iter().map(Vec::len).sum()
    }

    #[inline(always)]
    fn drain_each<F: FnMut(NodeId)>(&mut self, mut f: F) {
        for q in self.0.iter_mut() {
            for n in q.iter() {
                f(*n);
            }
            q.clear();
        }
    }
}

#[derive(Default)]
struct TickScheduler {
    queues_deque: [Queues; Self::NUM_QUEUES],
    /// Ticks due in the odd game tick of a redstone tick (only pistons cause these: work a
    /// piston causes in an odd game tick stays on odd game ticks).
    odd_deque: [Queues; Self::NUM_QUEUES],
    /// Set while the odd game tick runs: ticks scheduled now are due in odd game ticks.
    odd: bool,
    pos: usize,
    /// Ticks run so far (only used to time `far` ticks).
    now: u64,
    /// Ticks more than `NUM_QUEUES - 1` ahead (only burnt-out torches): due time, node,
    /// priority, odd game tick.
    far: Vec<(u64, NodeId, TickPriority, bool)>,
}

impl TickScheduler {
    const NUM_PRIORITIES: usize = 4;
    const NUM_QUEUES: usize = 16;

    /// Hands the pending ticks to the world. Returns the positions of the ones due in odd
    /// game ticks.
    fn reset<W: World>(
        &mut self,
        world: &mut W,
        blocks: &[impl AsRef<[(BlockPos, Block)]>],
    ) -> Vec<BlockPos> {
        let mut odd_positions = Vec::new();
        // The world runs ticks of one time and priority in the order they are handed over: a
        // `far` tick was scheduled before every tick the wheel holds for its redstone tick
        // (see `take_far`), so it goes first.
        for (due, node, priority, odd) in self.far.drain(..) {
            for (pos, _) in blocks[node.index()].as_ref().iter().copied() {
                world.schedule_tick(pos, (due - self.now) as u32, priority);
                if odd {
                    odd_positions.push(pos);
                }
            }
        }
        for (odd, deque) in [(false, &self.queues_deque), (true, &self.odd_deque)] {
            for (idx, queues) in deque.iter().enumerate() {
                let delay = if self.pos >= idx {
                    idx + Self::NUM_QUEUES
                } else {
                    idx
                } - self.pos;
                for (entries, priority) in queues.0.iter().zip(Self::priorities()) {
                    for node in entries {
                        let node_blocks = blocks[node.index()].as_ref();
                        if node_blocks.is_empty() {
                            warn!("Cannot schedule tick for node {:?} because block information is missing", node);
                            continue;
                        };
                        for (pos, _) in node_blocks.iter().copied() {
                            world.schedule_tick(pos, delay as u32, priority);
                            if odd {
                                odd_positions.push(pos);
                            }
                        }
                    }
                }
            }
        }
        for queues in self
            .queues_deque
            .iter_mut()
            .chain(self.odd_deque.iter_mut())
        {
            for queue in queues.0.iter_mut() {
                queue.clear();
            }
        }
        odd_positions
    }

    fn schedule_tick(&mut self, node: NodeId, delay: usize, priority: TickPriority) {
        if delay >= Self::NUM_QUEUES {
            self.far
                .push((self.now + delay as u64, node, priority, self.odd));
            return;
        }
        let deque = if self.odd {
            &mut self.odd_deque
        } else {
            &mut self.queues_deque
        };
        deque[(self.pos + delay) % Self::NUM_QUEUES].0[priority as usize].push(node);
    }

    fn queues_this_tick(&mut self) -> Queues {
        self.pos = (self.pos + 1) % Self::NUM_QUEUES;
        self.now += 1;
        let mut queues = mem::take(&mut self.queues_deque[self.pos]);
        self.take_far(&mut queues, false);
        queues
    }

    /// Moves the `far` ticks due now (in the even or the odd game tick) to the front of
    /// their queues. Ticks of one priority run in the order they were scheduled, and a far
    /// tick was scheduled before every tick the wheel holds for the same redstone tick: the
    /// interpreted engine runs a burnt-out torch's re-light check before a tick that a
    /// neighbour scheduled the tick before.
    fn take_far(&mut self, queues: &mut Queues, odd_half: bool) {
        if self.far.is_empty() {
            return;
        }
        let now = self.now;
        let mut due: [Vec<NodeId>; Self::NUM_PRIORITIES] = Default::default();
        self.far.retain(|&(at, node, priority, odd)| {
            if at == now && odd == odd_half {
                due[priority as usize].push(node);
                false
            } else {
                true
            }
        });
        for (queue, mut first) in queues.0.iter_mut().zip(due) {
            if !first.is_empty() {
                first.append(queue);
                *queue = first;
            }
        }
    }

    fn end_tick(&mut self, queues: Queues) {
        self.queues_deque[self.pos % Self::NUM_QUEUES] = queues;
    }

    /// The ticks due in the odd game tick of the current redstone tick.
    fn odd_queues_this_tick(&mut self) -> Queues {
        let mut queues = mem::take(&mut self.odd_deque[self.pos]);
        self.take_far(&mut queues, true);
        queues
    }

    fn end_odd_tick(&mut self, queues: Queues) {
        self.odd_deque[self.pos % Self::NUM_QUEUES] = queues;
    }

    /// Moves `node`'s pending ticks to odd game ticks (ticks handed over by the world).
    fn make_odd(&mut self, node: NodeId) {
        for (even, odd) in self.queues_deque.iter_mut().zip(self.odd_deque.iter_mut()) {
            for (e, o) in even.0.iter_mut().zip(odd.0.iter_mut()) {
                if let Some(i) = e.iter().position(|&n| n == node) {
                    e.remove(i);
                    o.push(node);
                }
            }
        }
        for entry in self.far.iter_mut() {
            if entry.1 == node {
                entry.3 = true;
            }
        }
    }

    fn priorities() -> [TickPriority; Self::NUM_PRIORITIES] {
        [
            TickPriority::Highest,
            TickPriority::Higher,
            TickPriority::High,
            TickPriority::Normal,
        ]
    }

    fn has_pending_ticks(&self) -> bool {
        if !self.far.is_empty() {
            return true;
        }
        for queues in self.queues_deque.iter().chain(self.odd_deque.iter()) {
            for queue in &queues.0 {
                if !queue.is_empty() {
                    return true;
                }
            }
        }
        false
    }
}

enum Event {
    NoteBlockPlay { noteblock_id: u16 },
}

#[derive(Default)]
pub struct DirectBackend {
    nodes: Nodes,
    forward_links: ForwardLinks,
    blocks: Vec<SmallVec<[(BlockPos, Block); 1]>>,
    pos_map: FxHashMap<BlockPos, NodeId>,
    scheduler: TickScheduler,
    events: Vec<Event>,
    noteblock_info: Vec<(SmallVec<[BlockPos; 1]>, Instrument, u8)>,
    parity: Parity,
    /// `Some` (the world clock) when torch burnout is on: redstone ticks run so far.
    clock: Option<u64>,
    /// Torch turn-off times in the last 30 rt, per torch node (torch burnout only).
    torch_toggles: FxHashMap<NodeId, SmallVec<[u64; 8]>>,
    /// The pistons and the blocks around them, when the region has pistons.
    sim: Option<Box<pistons::PistonSim>>,
    /// Piston nodes that got a block update since the requests were last handled.
    piston_requests: Vec<NodeId>,
    /// Set by a compile without the optimizing passes: every torch of the region is a node
    /// of its own, holding its one block.
    torch_nodes_exact: bool,
    /// Torch turn-offs since the last drain, when the log is on (`log_torch_offs`): the
    /// node and the tick it turned off in, counted from the compile.
    torch_offs: Option<Vec<(NodeId, u64)>>,
    /// Scheduled ticks run since the compile (`scheduled_ticks_run`).
    ticks_run: u64,
}

impl DirectBackend {
    fn schedule_tick(&mut self, node_id: NodeId, delay: usize, priority: TickPriority) {
        self.scheduler.schedule_tick(node_id, delay, priority);
    }

    fn set_node(&mut self, node_id: NodeId, powered: bool, new_power: u8) {
        let node = &mut self.nodes[node_id];
        let old_power = node.output_power;
        let old_powered = node.powered;

        node.changed = true;
        node.powered = powered;
        node.output_power = new_power;

        let links = self.forward_links.get(&node.fwd_link_range);
        let (power_links, tail_links) = links.split_at(links.len() - node.tail_links as usize);
        if !tail_links.is_empty() {
            notify_tail(
                &mut self.scheduler,
                &mut self.piston_requests,
                &mut self.nodes,
                tail_links,
                old_powered != powered,
                true,
            );
        }

        for forward_link in power_links {
            let side = forward_link.side();
            let distance = forward_link.ss();
            let update = forward_link.node();

            let update_ref = &mut self.nodes[update];
            let inputs = if side {
                &mut update_ref.side_inputs
            } else {
                &mut update_ref.default_inputs
            };

            let old_power = old_power.saturating_sub(distance);
            let new_power = new_power.saturating_sub(distance);

            if old_power == new_power {
                continue;
            }

            // Safety: signal strength is never larger than 15
            unsafe {
                *inputs.ss_counts.get_unchecked_mut(old_power as usize) -= 1;
                *inputs.ss_counts.get_unchecked_mut(new_power as usize) += 1;
            }

            update::update_node(
                &mut self.scheduler,
                &mut self.events,
                &mut self.piston_requests,
                &mut self.nodes,
                &self.forward_links,
                update,
            );
        }
    }
}

impl JITBackend for DirectBackend {
    fn inspect(&mut self, pos: BlockPos) {
        let Some(node_id) = self.pos_map.get(&pos) else {
            debug!("could not find node at pos {}", pos);
            return;
        };

        debug!("Node {:?}: {:#?}", node_id, self.nodes[*node_id]);
    }

    fn reset<W: World>(&mut self, world: &mut W, io_only: bool) {
        self.reset_pistons(world);
        let odd = self.scheduler.reset(world, &self.blocks);
        if let Some(state) = world.redstone_state_mut() {
            state.odd_ticks.extend(odd);
        }
        self.scheduler.now = 0;
        if let (Some(clock), Some(state)) = (self.clock, world.redstone_state_mut()) {
            state.clock = Some(clock);
            state.torch_toggles = self
                .torch_toggles
                .iter()
                .flat_map(|(node, times)| {
                    let pos = self.blocks[node.index()].first().map(|&(pos, _)| pos);
                    times.iter().filter_map(move |&t| Some((pos?, t)))
                })
                .collect();
            state.torch_toggles.sort_by_key(|&(_, t)| t);
        }
        self.torch_toggles.clear();
        self.clock = None;
        self.parity = Parity::LEGACY;
        self.torch_offs = None;
        self.torch_nodes_exact = false;
        self.ticks_run = 0;

        let nodes = std::mem::take(&mut self.nodes);

        for (i, node) in nodes.into_inner().iter().enumerate() {
            if matches!(node.ty, NodeType::Piston { .. } | NodeType::Removed) {
                continue;
            }
            for (pos, block) in self.blocks[i].iter().copied() {
                if matches!(node.ty, NodeType::Comparator { .. }) {
                    let block_entity = BlockEntity::Comparator {
                        output_strength: node.output_power,
                    };
                    world.set_block_entity(pos, block_entity);
                }

                if io_only && !node.is_io {
                    world.set_block(pos, block);
                }
            }
        }

        self.forward_links.clear();
        self.pos_map.clear();
        self.noteblock_info.clear();
        self.events.clear();
    }

    fn on_use_block(&mut self, pos: BlockPos) {
        let node_id = self.pos_map[&pos];
        let node = &self.nodes[node_id];
        match node.ty {
            NodeType::Button => {
                if node.powered {
                    return;
                }
                self.schedule_tick(node_id, 10, TickPriority::Normal);
                self.set_node(node_id, true, 15);
            }
            NodeType::Lever => {
                self.set_node(node_id, !node.powered, bool_to_ss(!node.powered));
            }
            _ => warn!("Tried to use a {:?} redpiler node", node.ty),
        }
        self.handle_idle_piston_requests();
    }

    fn set_pressure_plate(&mut self, pos: BlockPos, powered: bool) {
        let node_id = self.pos_map[&pos];
        let node = &self.nodes[node_id];
        match node.ty {
            NodeType::PressurePlate => {
                self.set_node(node_id, powered, bool_to_ss(powered));
            }
            _ => warn!("Tried to set pressure plate state for a {:?}", node.ty),
        }
        self.handle_idle_piston_requests();
    }

    fn set_world_state(
        &mut self,
        parity: Parity,
        clock: Option<u64>,
        torch_toggles: &[(BlockPos, u64)],
    ) {
        self.parity = parity;
        if parity.torch_burnout {
            let clock = clock.unwrap_or(0);
            self.clock = Some(clock);
            for &(pos, t) in torch_toggles {
                if let Some(&node) = self.pos_map.get(&pos)
                    && matches!(self.nodes[node].ty, NodeType::Torch)
                    && clock.saturating_sub(t) <= TORCH_TOGGLE_WINDOW_RT
                {
                    self.torch_toggles.entry(node).or_default().push(t);
                }
            }
        }
    }

    fn tick(&mut self) {
        if let Some(clock) = &mut self.clock {
            *clock += 1;
        }
        if self.sim.is_some() {
            self.tick_with_pistons();
            return;
        }
        let mut queues = self.scheduler.queues_this_tick();
        self.ticks_run += queues.len() as u64;

        queues.drain_each(|node_id| {
            self.tick_node(node_id);
        });

        self.scheduler.end_tick(queues);
    }

    fn flush<W: World>(&mut self, world: &mut W, io_only: bool) {
        for event in self.events.drain(..) {
            match event {
                Event::NoteBlockPlay { noteblock_id } => {
                    let (positions, instrument, note) = &self.noteblock_info[noteblock_id as usize];
                    for pos in positions.iter().copied() {
                        noteblock::play_note(world, pos, *instrument, *note);
                    }
                }
            }
        }
        self.flush_pistons(world);
        for (i, node) in self.nodes.inner_mut().iter_mut().enumerate() {
            if !node.changed || (io_only && !node.is_io) {
                continue;
            }
            node.changed = false;
            for (pos, block) in &mut self.blocks[i] {
                *block = node_block(node, *block);
                world.set_block(*pos, *block);
            }
        }
    }

    fn load_pistons<W: World>(
        &mut self,
        world: &W,
        bounds: (BlockPos, BlockPos),
        plan: crate::pistons::PistonPlan,
    ) {
        pistons::load(self, world, bounds, plan);
    }

    fn compile(
        &mut self,
        graph: CompileGraph,
        ticks: Vec<TickEntry>,
        options: &CompilerOptions,
        monitor: Arc<TaskMonitor>,
    ) {
        compile::compile(self, graph, ticks, options, monitor);
    }

    fn has_pending_ticks(&self) -> bool {
        self.scheduler.has_pending_ticks() || self.sim.as_ref().is_some_and(|s| s.busy())
    }

    fn log_torch_offs(&mut self, on: bool) -> bool {
        self.torch_offs = None;
        if !on {
            return false;
        }
        // The log is exact only if every torch is a node of its own with its block: the
        // optimizing passes fold and merge nodes, and pistons move and break torches.
        let exact = self.torch_nodes_exact
            && self.sim.is_none()
            && self
                .nodes
                .inner()
                .iter()
                .zip(&self.blocks)
                .all(|(node, blocks)| !matches!(node.ty, NodeType::Torch) || blocks.len() == 1);
        if exact {
            self.torch_offs = Some(Vec::new());
        }
        exact
    }

    fn scheduled_ticks_run(&self) -> u64 {
        self.ticks_run
    }

    fn memory(&self) -> Vec<(&'static str, usize)> {
        fn of<T>(v: &Vec<T>) -> usize {
            v.capacity() * mem::size_of::<T>()
        }
        let queues = self.scheduler.queues_deque.iter().chain(&self.scheduler.odd_deque);
        // a hash map keeps an entry and a control byte per slot, an eighth of them free
        let slots = (self.pos_map.capacity() * 8 / 7).next_power_of_two();
        let dust = |n: &&Node| matches!(n.ty, NodeType::Wire);
        vec![
            ("nodes", of(&self.nodes.nodes)),
            (
                "of these dust",
                self.nodes.inner().iter().filter(dust).count() * mem::size_of::<Node>(),
            ),
            ("links", self.forward_links.len() * mem::size_of::<node::ForwardLink>()),
            ("block lists", of(&self.blocks)),
            (
                "position map",
                slots * (mem::size_of::<(BlockPos, NodeId)>() + 1),
            ),
            (
                "queues",
                queues.flat_map(|q| &q.0).map(of).sum::<usize>(),
            ),
        ]
    }

    fn drain_torch_offs(&mut self, out: &mut Vec<(BlockPos, u64)>) {
        let Some(log) = &mut self.torch_offs else {
            return;
        };
        out.reserve(log.len());
        for (node, tick) in log.drain(..) {
            // `log_torch_offs` checked that every torch node has its block.
            out.push((self.blocks[node.index()][0].0, tick));
        }
    }
}

/// The block of a node as its state makes it.
fn node_block(node: &Node, mut block: Block) -> Block {
    if let Some(powered) = block_powered_mut(&mut block) {
        *powered = node.powered
    }
    if let Block::IronTrapdoor { open, .. } = &mut block {
        *open = node.powered;
    }
    if let Block::RedstoneWire(wire) = &mut block {
        wire.power = node.output_power
    };
    if let Block::Repeater(repeater) = &mut block {
        repeater.locked = node.locked;
    }
    block
}

/// A piston got a block update: remember it until the requests are handled.
fn request_piston_update(requests: &mut Vec<NodeId>, node_id: NodeId, node: &mut Node) {
    // `pending_tick` is otherwise unused for pistons: it marks a request.
    if !node.pending_tick {
        node.pending_tick = true;
        requests.push(node_id);
    }
}

/// An observer's watched node changed: schedule its pulse unless it is on or already pending.
#[inline(never)]
fn observer_schedule_pulse(scheduler: &mut TickScheduler, nodes: &mut Nodes, observer: NodeId) {
    let node = &mut nodes[observer];
    if !node.powered && !node.pending_tick {
        schedule_tick(scheduler, observer, node, 1, TickPriority::Normal);
    }
}

/// A node's state changed: observers watching it see it if `observed` (its block state
/// changed), and pistons it gives block updates to get them if `updates`.
#[inline(never)]
fn notify_tail(
    scheduler: &mut TickScheduler,
    piston_requests: &mut Vec<NodeId>,
    nodes: &mut Nodes,
    tail: &[node::ForwardLink],
    observed: bool,
    updates: bool,
) {
    for link in tail {
        if link.is_update() {
            if updates {
                let piston = link.node();
                request_piston_update(piston_requests, piston, &mut nodes[piston]);
            }
        } else if observed {
            observer_schedule_pulse(scheduler, nodes, link.node());
        }
    }
}

/// [`notify_tail`] for the node `node_id`.
fn notify_node_tail(
    scheduler: &mut TickScheduler,
    piston_requests: &mut Vec<NodeId>,
    nodes: &mut Nodes,
    forward_links: &ForwardLinks,
    node_id: NodeId,
    observed: bool,
    updates: bool,
) {
    let node = &nodes[node_id];
    let links = forward_links.get(&node.fwd_link_range);
    let tail = &links[links.len() - node.tail_links as usize..];
    notify_tail(scheduler, piston_requests, nodes, tail, observed, updates);
}

/// Set node for use in `update`. None of the nodes here have usable output power,
/// so this function does not set that.
fn set_node(node: &mut Node, powered: bool) {
    node.powered = powered;
    node.changed = true;
}

fn set_node_locked(node: &mut Node, locked: bool) {
    node.locked = locked;
    node.changed = true;
}

fn schedule_tick(
    scheduler: &mut TickScheduler,
    node_id: NodeId,
    node: &mut Node,
    delay: usize,
    priority: TickPriority,
) {
    node.pending_tick = true;
    scheduler.schedule_tick(node_id, delay, priority);
}

fn get_bool_input(node: &Node) -> bool {
    // During compilation its ensured all signal strength buckets add up to 255
    // So if and only if the zero bucket contains 255 is the input zero
    node.default_inputs.ss_counts[0] != 255
}

fn get_bool_side(node: &Node) -> bool {
    node.side_inputs.ss_counts[0] != 255
}

fn last_index_positive(array: &[u8; 16]) -> u32 {
    // Note: this might be slower on big-endian systems
    let value = u128::from_le_bytes(*array);
    if value == 0 {
        0
    } else {
        15 - (value.leading_zeros() >> 3)
    }
}

fn get_all_input(node: &Node) -> (u8, u8) {
    let input_power = last_index_positive(&node.default_inputs.ss_counts) as u8;

    let side_input_power = last_index_positive(&node.side_inputs.ss_counts) as u8;

    (input_power, side_input_power)
}

// This function is optimized for input values from 0 to 15 and does not work correctly outside that
// range
fn calculate_comparator_output(mode: ComparatorMode, input_strength: u8, power_on_sides: u8) -> u8 {
    let difference = input_strength.wrapping_sub(power_on_sides);
    if difference <= 15 {
        match mode {
            ComparatorMode::Compare => input_strength,
            ComparatorMode::Subtract => difference,
        }
    } else {
        0
    }
}

impl fmt::Display for DirectBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "digraph {{")?;
        for (id, node) in self.nodes.inner().iter().enumerate() {
            if matches!(node.ty, NodeType::Wire) {
                continue;
            }
            let label = match node.ty {
                NodeType::Repeater { delay, .. } => format!("Repeater({})", delay),
                NodeType::Torch => "Torch".to_string(),
                NodeType::Comparator { mode, .. } => format!(
                    "Comparator({})",
                    match mode {
                        ComparatorMode::Compare => "Cmp",
                        ComparatorMode::Subtract => "Sub",
                    }
                ),
                NodeType::Lamp => "Lamp".to_string(),
                NodeType::Button => "Button".to_string(),
                NodeType::Lever => "Lever".to_string(),
                NodeType::PressurePlate => "PressurePlate".to_string(),
                NodeType::Trapdoor => "Trapdoor".to_string(),
                NodeType::Wire => "Wire".to_string(),
                NodeType::Constant => format!("Constant({})", node.output_power),
                NodeType::NoteBlock { .. } => "NoteBlock".to_string(),
                NodeType::Observer => "Observer".to_string(),
                NodeType::Piston { .. } => "Piston".to_string(),
                NodeType::Removed => continue,
            };
            let pos = if !self.blocks[id].is_empty() {
                let mut string = String::new();
                for (idx, (pos, _)) in self.blocks[id].iter().enumerate() {
                    if idx != 0 {
                        write!(&mut string, "; ")?;
                    }
                    write!(&mut string, "{}, {}, {}", pos.x, pos.y, pos.z)?;
                }
                string
            } else {
                "No Pos".to_string()
            };
            writeln!(f, "    n{} [ label = \"{}\\n({})\" ];", id, label, pos)?;
            for link in self.forward_links.get(&node.fwd_link_range) {
                let out_index = link.node().index();
                let distance = link.ss();
                let color = if link.side() { ",color=\"blue\"" } else { "" };
                writeln!(
                    f,
                    "    n{} -> n{} [ label = \"{}\"{} ];",
                    id, out_index, distance, color
                )?;
            }
        }
        writeln!(f, "}}")
    }
}
