//! The folded engine: wire-level redpiler for builds of hundreds of millions of blocks.
//!
//! It computes what the direct backend computes without the optimizing passes, tick for tick:
//! every torch, repeater, comparator, lamp and lever is a node of its own with its position,
//! its turn-offs are logged and its scheduled ticks are counted. Only the dust is gone.
//!
//! **Why leaving out the dust changes nothing.** In redpiler's graph dust is a leaf. The input
//! search (`passes::frontend::input_search`) follows the dust from every node back to the
//! components that power it and links those to the node directly, with the distance as the
//! link's weight; dust is never the source of a power link, only its target, so that its level
//! can be read. A dust node's update stores the level and nothing else: it schedules no tick
//! and tells no other node (only observers and pistons are told about dust, and a region that
//! has one is refused here). Take the dust nodes away and every other node has the links it
//! had, in the order it had them, gets the updates it got and schedules the ticks it scheduled.
//!
//! **A dust level is still there to be read.** It is the largest of `strength - distance` over
//! the components that power the dust, which is what the dust node held.
//! [`FoldedSim::watch`] finds those components for the positions somebody wants to read, and
//! [`FoldedSim::state`] works the level out when it is asked for.
//!
//! **Memory.** A node is 8 bytes and 2 for its position, a link 4, a comparator 40 more. The
//! compile runs over the world strip by strip on several threads and needs the world only until
//! the links are found.
//!
//! What it does not run (it says so, see [`Refused`]): pistons, observers and torch burnout as
//! an engine behaviour (`Parity::torch_burnout`; the log is there to measure burnout instead).

mod compile;

pub use compile::Refused;

use crate::passes::Searcher;
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::blocks::{Block, ComparatorMode};
use mchprs_blocks::BlockPos;
use mchprs_world::sparse::SparseWorld;
use mchprs_world::{SectionWorld, TickPriority, World};
use rustc_hash::FxHashMap;

/// Type and state of a node, packed (`Node::flags`).
mod flag {
    /// Bits 0 to 2: `Kind`.
    pub const KIND: u16 = 0b111;
    /// Bits 3 and 4: a repeater's delay - 1.
    pub const DELAY_SHIFT: u16 = 3;
    /// A repeater or comparator with a repeater or comparator in front of it.
    pub const FACING_DIODE: u16 = 1 << 5;
    pub const POWERED: u16 = 1 << 6;
    pub const LOCKED: u16 = 1 << 7;
    pub const PENDING: u16 = 1 << 8;
}

/// What a node does. The order is the order in which a node updates its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u16)]
enum Kind {
    Repeater = 0,
    Torch = 1,
    Comparator = 2,
    Lamp = 3,
    /// Follows its input at once and powers nothing: iron trapdoor, note block (silent here).
    Follower = 4,
    /// Lever and pressure plate: changes when somebody uses it.
    Lever = 5,
    Button = 6,
    /// Constant power (`Node::on` is its strength).
    Constant = 7,
}

impl Kind {
    #[inline(always)]
    fn of(flags: u16) -> Kind {
        // Safety: every value of three bits is a kind.
        unsafe { std::mem::transmute(flags & flag::KIND) }
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    flags: u16,
    /// How many of its inputs have power (from behind; at a comparator see [`Comparator`]).
    on: u8,
    /// How many of its side inputs have power.
    side: u8,
    /// Its first link, or `NO_LINKS`. For a comparator: its place in `FoldedSim::comparators`.
    links: u32,
}

const NO_LINKS: u32 = u32::MAX;

#[derive(Debug, Clone)]
struct Comparator {
    /// How many inputs give each strength.
    rear: [u8; 16],
    side: [u8; 16],
    links: u32,
    output: u8,
    /// The strength of the container behind the block it reads, or `NO_FAR_INPUT`.
    far_input: u8,
    subtract: bool,
}

const NO_FAR_INPUT: u8 = u8::MAX;

impl Comparator {
    fn compute(&self) -> u8 {
        fn strongest(counts: &[u8; 16]) -> u8 {
            // Bucket 0 is not kept: no input and only inputs without power are the same.
            let value = u128::from_le_bytes(*counts);
            if value == 0 {
                0
            } else {
                (15 - (value.leading_zeros() >> 3)) as u8
            }
        }
        let mut input = strongest(&self.rear);
        if self.far_input != NO_FAR_INPUT && input < 15 {
            input = self.far_input;
        }
        let side = strongest(&self.side);
        if self.subtract {
            input.saturating_sub(side)
        } else if input >= side {
            input
        } else {
            0
        }
    }
}

/// A link: the target node (26 bits), whether it is the last link of its source, whether it
/// ends at the target's side, and the distance along the dust (0 to 14).
#[derive(Debug, Clone, Copy)]
struct Link(u32);

/// The most nodes a link can name.
const MAX_NODES: usize = 1 << 26;

impl Link {
    fn new(node: u32, side: bool, distance: u8) -> Link {
        debug_assert!((node as usize) < MAX_NODES && distance < 15);
        Link(node << 6 | (side as u32) << 4 | distance as u32)
    }
    const LAST: u32 = 1 << 5;
    #[inline(always)]
    fn node(self) -> usize {
        (self.0 >> 6) as usize
    }
    #[inline(always)]
    fn last(self) -> bool {
        self.0 & Link::LAST != 0
    }
    #[inline(always)]
    fn side(self) -> bool {
        self.0 & (1 << 4) != 0
    }
    #[inline(always)]
    fn distance(self) -> u8 {
        (self.0 & 15) as u8
    }
}

/// Scheduled ticks by the redstone tick they are due in and their priority. No delay is longer
/// than a button's 10.
#[derive(Default)]
struct Wheel {
    slots: [[Vec<u32>; 4]; 16],
    at: usize,
}

impl Wheel {
    #[inline(always)]
    fn push(&mut self, node: u32, delay: usize, priority: TickPriority) {
        debug_assert!((1..16).contains(&delay));
        self.slots[(self.at + delay) & 15][priority as usize].push(node);
    }
}

/// The state of one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockState {
    /// Powered or lit. Dust: its level is not 0.
    pub powered: bool,
    /// A locked repeater.
    pub locked: bool,
    /// The signal strength it gives (dust: its level; a lamp: 0 or 15).
    pub strength: u8,
}

/// A compiled region. See the module's documentation.
pub struct FoldedSim {
    /// Chunks along x, chunk sections along y, chunks along z.
    size: (i32, i32, i32),
    /// Per section (x, then z, then y): its first node, and at the end the number of nodes.
    /// Nodes are numbered as the direct backend numbers them.
    sections: Vec<u32>,
    /// The section of every 16th node (`pos_of` starts there).
    guide: Vec<u32>,
    /// Per node: its place in its section, `x << 8 | y << 4 | z`.
    places: Vec<u16>,
    nodes: Vec<Node>,
    links: Vec<Link>,
    comparators: Vec<Comparator>,
    wheel: Wheel,
    /// Redstone ticks run since the compile.
    now: u64,
    pending: u64,
    ticks_run: u64,
    /// Torch turn-offs since the last drain: node and tick.
    torch_offs: Option<Vec<(u32, u64)>>,
    /// Watched dust: its first entry in `feeds`, or `NO_LINKS` for dust nothing powers.
    watched: FxHashMap<BlockPos, u32>,
    /// What powers the watched dust: links with the source in the place of the target.
    feeds: Vec<Link>,
    /// Nodes whose state did not agree with their inputs at the compile, without a tick
    /// scheduled that would settle it.
    stale: usize,
}

/// How to compile.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Threads (0: all of the machine's).
    pub threads: usize,
    /// Every node updates its targets kind by kind in the opposite order. One update that
    /// schedules a torch and a comparator for the same time and priority then runs them the other
    /// way round; neither order is Minecraft's own, so a build that behaves differently with
    /// this set depends on something it must not depend on.
    pub reverse_kinds: bool,
}

impl FoldedSim {
    /// Compiles the whole of `world`. Takes the world's scheduled ticks from `ticks` as
    /// `Compiler::compile` does.
    pub fn compile<W: SectionWorld>(
        world: &W,
        ticks: &[mchprs_world::TickEntry],
        options: Options,
    ) -> Result<FoldedSim, Refused> {
        compile::compile(world, ticks, options)
    }

    fn section_of(&self, pos: BlockPos) -> Option<usize> {
        let (x, y, z) = (pos.x >> 4, pos.y >> 4, pos.z >> 4);
        let inside = |v: i32, size: i32| (0..size).contains(&v);
        (inside(x, self.size.0) && inside(y, self.size.1) && inside(z, self.size.2))
            .then(|| section_index(self.size, x, y, z))
    }

    fn node_at(&self, pos: BlockPos) -> Option<usize> {
        let section = self.section_of(pos)?;
        find_node(&self.sections, &self.places, section, pos)
    }

    fn pos_of(&self, node: usize) -> BlockPos {
        let mut section = self.guide[node / GUIDE] as usize;
        while self.sections[section + 1] as usize <= node {
            section += 1;
        }
        let (_, height, depth) = self.size;
        let (y, chunk) = (section as i32 % height, section as i32 / height);
        let place = self.places[node] as i32;
        BlockPos::new(
            (chunk / depth) << 4 | place >> 8,
            y << 4 | (place >> 4 & 15),
            (chunk % depth) << 4 | (place & 15),
        )
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Components that did not agree with their inputs when the world was compiled and have no
    /// tick scheduled: the interpreted engine wakes one at any block update beside it, this
    /// engine (like the direct backend) when an input changes. 0 in a settled world.
    pub fn stale_components(&self) -> usize {
        self.stale
    }

    /// Bytes allocated, by structure.
    pub fn memory(&self) -> Vec<(&'static str, usize)> {
        fn of<T>(v: &Vec<T>) -> usize {
            v.capacity() * std::mem::size_of::<T>()
        }
        vec![
            ("nodes", of(&self.nodes)),
            ("positions", of(&self.places) + of(&self.sections) + of(&self.guide)),
            ("links", of(&self.links)),
            ("comparators", of(&self.comparators)),
            ("queues", self.wheel.slots.iter().flatten().map(of).sum::<usize>()),
            ("turn-off log", self.torch_offs.as_ref().map_or(0, of)),
            ("watched dust", of(&self.feeds) + self.watched.capacity() * 17),
        ]
    }

    /// Makes the dust at `positions` readable with [`FoldedSim::state`]. `world` is the
    /// compiled world (its dust levels do not matter). Components need no watching; positions
    /// that hold neither are ignored.
    pub fn watch<W: World>(&mut self, world: &W, positions: impl IntoIterator<Item = BlockPos>) {
        let mut searcher = Searcher::new(world, None);
        for pos in positions {
            let block = world.get_block(pos);
            if !matches!(block, Block::RedstoneWire(_)) || self.watched.contains_key(&pos) {
                continue;
            }
            searcher.links.clear();
            searcher.search_node(pos, block);
            let first = self.feeds.len();
            for found in &searcher.links {
                if found.link.ss < 15 {
                    let source = self.node_at(found.source).unwrap_or_else(|| {
                        panic!("the dust at {pos} was not in the compiled world: nothing known at {}", found.source)
                    });
                    self.feeds.push(Link::new(source as u32, false, found.link.ss));
                }
            }
            let first = close_links(&mut self.feeds, first);
            self.watched.insert(pos, first);
        }
    }

    fn strength(&self, node: usize) -> u8 {
        let n = &self.nodes[node];
        match Kind::of(n.flags) {
            Kind::Comparator => self.comparators[n.links as usize].output,
            Kind::Constant => n.on,
            _ if n.flags & flag::POWERED != 0 => 15,
            _ => 0,
        }
    }

    /// The state of the block at `pos` now: a component, or dust that is watched. `None` for
    /// everything else.
    pub fn state(&self, pos: BlockPos) -> Option<BlockState> {
        if let Some(node) = self.node_at(pos) {
            let flags = self.nodes[node].flags;
            return Some(BlockState {
                powered: flags & flag::POWERED != 0,
                locked: flags & flag::LOCKED != 0,
                strength: self.strength(node),
            });
        }
        let mut at = *self.watched.get(&pos)?;
        let mut strength = 0;
        while at != NO_LINKS {
            let feed = self.feeds[at as usize];
            strength = strength.max(self.strength(feed.node()).saturating_sub(feed.distance()));
            at = if feed.last() { NO_LINKS } else { at + 1 };
        }
        Some(BlockState {
            powered: strength > 0,
            locked: false,
            strength,
        })
    }

    /// Writes the state of every component and of all dust into `world` (the compiled one) and
    /// hands it the scheduled ticks: any other engine can go on from there.
    pub fn write_back<W: SectionWorld>(&self, world: &mut W) {
        let (sx, sy, sz) = self.size;
        let mut dust = Vec::new();
        {
            let mut searcher = Searcher::new(&*world, None);
            for (x, z, y) in (0..sx).flat_map(|x| (0..sz).flat_map(move |z| (0..sy).map(move |y| (x, z, y)))) {
                let mut cells = [0; 4096];
                if !world.read_section(x, y, z, &mut cells) {
                    continue;
                }
                for (i, &id) in cells.iter().enumerate() {
                    let Block::RedstoneWire(mut wire) = Block::from_id(id as u32) else {
                        continue;
                    };
                    let i = i as i32;
                    let pos = BlockPos::new(x << 4 | (i & 15), y << 4 | i >> 8, z << 4 | (i >> 4 & 15));
                    searcher.links.clear();
                    searcher.search_node(pos, Block::RedstoneWire(wire));
                    wire.power = searcher
                        .links
                        .iter()
                        .map(|f| self.strength(self.node_at(f.source).unwrap()).saturating_sub(f.link.ss))
                        .max()
                        .unwrap_or(0);
                    dust.push((pos, Block::RedstoneWire(wire)));
                }
            }
        }
        for (pos, block) in dust {
            world.set_block(pos, block);
        }
        for node in 0..self.nodes.len() {
            let pos = self.pos_of(node);
            let flags = self.nodes[node].flags;
            if Kind::of(flags) == Kind::Constant {
                continue;
            }
            let mut block = world.get_block(pos);
            let powered = flags & flag::POWERED != 0;
            if let Some(p) = crate::block_powered_mut(&mut block) {
                *p = powered;
            }
            match &mut block {
                Block::IronTrapdoor { open, .. } => *open = powered,
                Block::Repeater(repeater) => repeater.locked = flags & flag::LOCKED != 0,
                Block::Comparator(_) => world.set_block_entity(
                    pos,
                    BlockEntity::Comparator {
                        output_strength: self.strength(node),
                    },
                ),
                _ => {}
            }
            world.set_block(pos, block);
        }
        for delay in 1..16 {
            for (nodes, priority) in self.wheel.slots[(self.wheel.at + delay) & 15].iter().zip([
                TickPriority::Highest,
                TickPriority::Higher,
                TickPriority::High,
                TickPriority::Normal,
            ]) {
                for &node in nodes {
                    world.schedule_tick(self.pos_of(node as usize), delay as u32, priority);
                }
            }
        }
    }

    /// `world` (the compiled one) with every component and all dust in the state it is in now,
    /// comparator outputs included. Scheduled ticks are not part of it.
    pub fn snapshot(&self, world: &SparseWorld, threads: usize) -> Result<SparseWorld, Refused> {
        self.snapshot_strips(world, threads)
    }

    pub fn has_pending_ticks(&self) -> bool {
        self.pending > 0
    }

    /// Scheduled ticks run since the compile (`Compiler::scheduled_ticks_run`).
    pub fn scheduled_ticks_run(&self) -> u64 {
        self.ticks_run
    }

    /// Redstone ticks run since the compile.
    pub fn now(&self) -> u64 {
        self.now
    }

    /// Turns the log of torch turn-offs on or off; it starts empty. Every torch is a node, so
    /// the log can always be had (`Compiler::log_torch_offs`).
    pub fn log_torch_offs(&mut self, on: bool) {
        self.torch_offs = on.then(Vec::new);
    }

    /// Moves the torch turn-offs logged since the last call to `out`, oldest first: the torch
    /// and the tick it turned off in, counted from the compile (the first tick is 0).
    pub fn drain_torch_offs(&mut self, out: &mut Vec<(BlockPos, u64)>) {
        let Some(mut log) = self.torch_offs.take() else {
            return;
        };
        out.extend(log.iter().map(|&(node, tick)| (self.pos_of(node as usize), tick)));
        log.clear();
        self.torch_offs = Some(log);
    }

    /// A player uses the lever or button at `pos`.
    pub fn on_use_block(&mut self, pos: BlockPos) {
        let node = self.node_at(pos).expect("no lever or button there");
        let powered = self.nodes[node].flags & flag::POWERED != 0;
        match Kind::of(self.nodes[node].flags) {
            Kind::Lever => self.set_digital(node, !powered),
            Kind::Button if !powered => {
                self.schedule(node, 10, TickPriority::Normal);
                self.set_digital(node, true);
            }
            Kind::Button => {}
            kind => panic!("cannot use a {kind:?}"),
        }
    }

    /// Every component looks at its inputs once, as if each block of the region got a block
    /// update: what does not agree with its inputs changes or schedules the tick that settles
    /// it. For a build that was put together with block states of no particular meaning.
    pub fn wake(&mut self) {
        for index in 0..self.nodes.len() {
            match Kind::of(self.nodes[index].flags) {
                Kind::Comparator => self.look_comparator(index),
                kind => self.look(index, kind),
            }
        }
    }

    /// Runs one redstone tick and returns how many scheduled ticks it had.
    pub fn tick(&mut self) -> u64 {
        self.now += 1;
        self.wheel.at = (self.wheel.at + 1) & 15;
        if self.pending == 0 {
            return 0;
        }
        let at = self.wheel.at;
        // Every delay is at least 1 and at most 10: nothing is scheduled into this slot while
        // it runs.
        let mut slot = std::mem::take(&mut self.wheel.slots[at]);
        let ran: u64 = slot.iter().map(|q| q.len() as u64).sum();
        for queue in &mut slot {
            for i in 0..queue.len() {
                self.fetch_ahead(queue, i);
                self.tick_node(queue[i] as usize);
            }
            queue.clear();
        }
        self.wheel.slots[at] = slot;
        self.pending -= ran;
        self.ticks_run += ran;
        ran
    }

    /// The nodes of a queue lie anywhere in memory. In a region much bigger than the cache nearly
    /// every tick would wait for its node, then for its links, then for its first target; asked
    /// for some ticks ahead, one after the other, they are there in time.
    #[inline(always)]
    fn fetch_ahead(&self, queue: &[u32], i: usize) {
        if let Some(&node) = queue.get(i + 12) {
            prefetch(&self.nodes, node as usize);
        }
        // (a comparator's `links` is no place in `links`: then this fetches something useless)
        if let Some(&node) = queue.get(i + 8) {
            prefetch(&self.links, self.nodes[node as usize].links as usize);
        }
        if let Some(&node) = queue.get(i + 4)
            && let Some(link) = self.links.get(self.nodes[node as usize].links as usize)
        {
            prefetch(&self.nodes, link.node());
        }
    }

    #[inline(always)]
    fn schedule(&mut self, node: usize, delay: usize, priority: TickPriority) {
        self.nodes[node].flags |= flag::PENDING;
        self.pending += 1;
        self.wheel.push(node as u32, delay, priority);
    }

    /// `DirectBackend::tick_node`.
    fn tick_node(&mut self, index: usize) {
        let node = &mut self.nodes[index];
        node.flags &= !flag::PENDING;
        let flags = node.flags;
        let powered = flags & flag::POWERED != 0;
        match Kind::of(flags) {
            Kind::Repeater => {
                if flags & flag::LOCKED != 0 {
                    return;
                }
                let should_be_powered = node.on != 0;
                if powered && !should_be_powered {
                    self.set_digital(index, false);
                } else if !powered {
                    if !should_be_powered {
                        self.schedule(index, delay(flags), TickPriority::Higher);
                    }
                    self.set_digital(index, true);
                }
            }
            Kind::Torch => {
                let should_be_powered = node.on == 0;
                if powered != should_be_powered {
                    if !should_be_powered && let Some(log) = &mut self.torch_offs {
                        log.push((index as u32, self.now - 1));
                    }
                    self.set_digital(index, should_be_powered);
                }
            }
            Kind::Comparator => {
                let comparator = &self.comparators[node.links as usize];
                let (old, new) = (comparator.output, comparator.compute());
                if new != old {
                    self.set_comparator(index, old, new);
                }
            }
            Kind::Lamp => {
                if powered && node.on == 0 {
                    node.flags &= !flag::POWERED;
                }
            }
            Kind::Button => {
                if powered {
                    self.set_digital(index, false);
                }
            }
            Kind::Follower | Kind::Lever | Kind::Constant => {}
        }
    }

    /// Turns a node on or off and tells its targets (`DirectBackend::set_node`).
    #[inline(always)]
    fn set_digital(&mut self, index: usize, powered: bool) {
        let node = &mut self.nodes[index];
        let old = if node.flags & flag::POWERED != 0 { 15 } else { 0 };
        node.flags = node.flags & !flag::POWERED | if powered { flag::POWERED } else { 0 };
        let first = node.links;
        self.send(first, old, if powered { 15 } else { 0 });
    }

    fn set_comparator(&mut self, index: usize, old: u8, new: u8) {
        let node = &mut self.nodes[index];
        node.flags = node.flags & !flag::POWERED | if new > 0 { flag::POWERED } else { 0 };
        let comparator = &mut self.comparators[node.links as usize];
        comparator.output = new;
        let first = comparator.links;
        self.send(first, old, new);
    }

    #[inline(always)]
    fn send(&mut self, first: u32, old: u8, new: u8) {
        if first == NO_LINKS {
            return;
        }
        let mut at = first as usize;
        loop {
            let link = self.links[at];
            at += 1;
            let old = old.saturating_sub(link.distance());
            let new = new.saturating_sub(link.distance());
            if old != new {
                self.receive(link.node(), link.side(), old, new);
            }
            if link.last() {
                return;
            }
        }
    }

    /// An input of a node goes from `old` to `new` (they differ), and the node looks at its
    /// inputs (`update::update_node`).
    #[inline(always)]
    fn receive(&mut self, index: usize, side: bool, old: u8, new: u8) {
        let node = &mut self.nodes[index];
        let kind = Kind::of(node.flags);
        if kind == Kind::Comparator {
            return self.receive_comparator(index, side, old, new);
        }
        // one of `old` and `new` is 0, or neither is and the count stays
        let count = if side { &mut node.side } else { &mut node.on };
        *count = *count + (old == 0) as u8 - (new == 0) as u8;
        self.look(index, kind);
    }

    /// A node other than a comparator looks at its inputs.
    #[inline(always)]
    fn look(&mut self, index: usize, kind: Kind) {
        let node = &mut self.nodes[index];
        let flags = node.flags;
        let powered = flags & flag::POWERED != 0;
        match kind {
            Kind::Repeater => {
                let locked = node.side != 0;
                node.flags = flags & !flag::LOCKED | if locked { flag::LOCKED } else { 0 };
                if locked || flags & flag::PENDING != 0 {
                    return;
                }
                let should_be_powered = node.on != 0;
                if should_be_powered != powered {
                    let priority = if flags & flag::FACING_DIODE != 0 {
                        TickPriority::Highest
                    } else if !should_be_powered {
                        TickPriority::Higher
                    } else {
                        TickPriority::High
                    };
                    self.schedule(index, delay(flags), priority);
                }
            }
            Kind::Torch => {
                if flags & flag::PENDING == 0 && powered != (node.on == 0) {
                    self.schedule(index, 1, TickPriority::Normal);
                }
            }
            Kind::Lamp => {
                let should_be_lit = node.on != 0;
                if powered && !should_be_lit {
                    // the direct backend asks again at every update of a lamp that is going out
                    self.schedule(index, 2, TickPriority::Normal);
                } else if !powered && should_be_lit {
                    node.flags |= flag::POWERED;
                }
            }
            Kind::Follower => {
                node.flags = flags & !flag::POWERED | if node.on != 0 { flag::POWERED } else { 0 };
            }
            Kind::Comparator | Kind::Lever | Kind::Button | Kind::Constant => {}
        }
    }

    fn receive_comparator(&mut self, index: usize, side: bool, old: u8, new: u8) {
        let node = &self.nodes[index];
        let comparator = &mut self.comparators[node.links as usize];
        let counts = if side { &mut comparator.side } else { &mut comparator.rear };
        // bucket 0 stays empty (`Comparator::compute`)
        if old != 0 {
            counts[old as usize] -= 1;
        }
        if new != 0 {
            counts[new as usize] += 1;
        }
        self.look_comparator(index);
    }

    #[inline(always)]
    fn look_comparator(&mut self, index: usize) {
        let node = &self.nodes[index];
        let comparator = &self.comparators[node.links as usize];
        if node.flags & flag::PENDING == 0 && comparator.compute() != comparator.output {
            let priority = if node.flags & flag::FACING_DIODE != 0 {
                TickPriority::High
            } else {
                TickPriority::Normal
            };
            self.schedule(index, 1, priority);
        }
    }
}

/// Nodes per entry of `FoldedSim::guide`.
const GUIDE: usize = 16;

/// Asks for `v[i]` to be brought into the cache. Any `i` will do.
#[inline(always)]
fn prefetch<T>(v: &[T], i: usize) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        // Safety: a prefetch reads nothing the program can see and never faults.
        _mm_prefetch(v.as_ptr().wrapping_add(i).cast(), _MM_HINT_T0);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (v, i);
}

#[inline(always)]
fn delay(flags: u16) -> usize {
    (flags >> flag::DELAY_SHIFT & 3) as usize + 1
}

fn section_index(size: (i32, i32, i32), x: i32, y: i32, z: i32) -> usize {
    (x as usize * size.2 as usize + z as usize) * size.1 as usize + y as usize
}

fn place(pos: BlockPos) -> u16 {
    ((pos.x & 15) << 8 | (pos.y & 15) << 4 | (pos.z & 15)) as u16
}

fn find_node(sections: &[u32], places: &[u16], section: usize, pos: BlockPos) -> Option<usize> {
    let (first, end) = (sections[section] as usize, sections[section + 1] as usize);
    let i = places[first..end].binary_search(&place(pos)).ok()?;
    Some(first + i)
}

/// Marks the end of the links pushed since `first` and returns where they start.
fn close_links(links: &mut [Link], first: usize) -> u32 {
    if first == links.len() {
        return NO_LINKS;
    }
    links.last_mut().unwrap().0 |= Link::LAST;
    u32::try_from(first).expect("over 4 billion links")
}
