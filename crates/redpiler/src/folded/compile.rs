//! Builds a [`FoldedSim`] from a world, strip by strip (a strip is one chunk wide along x) on
//! several threads.
//!
//! 1. Every section is read once and its components are numbered in the order of
//!    `for_each_block_optimized`: the order of the direct backend's nodes.
//! 2. The inputs of every component are searched with the front end's own [`Searcher`], over a
//!    window of 5 x 5 chunks held as a plain array ([`Window`]).
//! 3. The links, found from target to source, are turned around: each source gets its targets
//!    by kind, and within a kind by number, as the direct backend sorts them. (That backend
//!    leaves the order of the kinds to a randomly seeded `HashMap`; here it is fixed.)

use super::*;
use crate::compile_graph::{LinkType, NodeType};
use crate::passes::identify_block;
use mchprs_world::{Parity, RedstoneState, TickEntry};
use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// A block the folded engine cannot run, or a limit the region is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub pos: Option<BlockPos>,
    pub what: String,
}

impl Refused {
    fn at(pos: BlockPos, what: impl Into<String>) -> Refused {
        Refused {
            pos: Some(pos),
            what: what.into(),
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pos {
            Some(pos) => write!(f, "redpiler's folded engine cannot run {} at {}", self.what, pos),
            None => write!(f, "redpiler's folded engine cannot run {}", self.what),
        }
    }
}

impl std::error::Error for Refused {}

/// What a block state means to the compile.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Not a node: air, solid blocks, dust, signs.
    Nothing,
    /// Perhaps a node (`identify_block` decides).
    Component,
    Refused(&'static str),
}

fn classify(block: Block) -> Class {
    match block {
        Block::Air | Block::RedstoneWire(_) => Class::Nothing,
        Block::Observer { .. } => Class::Refused("an observer"),
        Block::Piston { .. }
        | Block::StickyPiston { .. }
        | Block::PistonHead { .. }
        | Block::MovingPiston { .. } => Class::Refused("a piston"),
        _ => Class::Component,
    }
}

/// `block` in the state `variant` stands for: dust at that level, a repeater powered (bit 0) and
/// locked (bit 1), anything else that has a state powered or lit (bit 0).
fn with_state(mut block: Block, variant: u8) -> Block {
    if let Some(powered) = crate::block_powered_mut(&mut block) {
        *powered = variant & 1 != 0;
    }
    match &mut block {
        Block::RedstoneWire(wire) => wire.power = variant,
        Block::Repeater(repeater) => repeater.locked = variant & 2 != 0,
        Block::IronTrapdoor { open, .. } => *open = variant & 1 != 0,
        _ => {}
    }
    block
}

/// Block states by id, looked up instead of decoded.
struct BlockTable {
    blocks: Vec<Block>,
    classes: Vec<Class>,
}

impl BlockTable {
    fn new() -> BlockTable {
        let blocks: Vec<Block> = (0..1 << 15).map(Block::from_id).collect();
        let classes = blocks.iter().map(|&b| classify(b)).collect();
        BlockTable { blocks, classes }
    }
}

/// What the first pass finds in a strip.
#[derive(Default)]
struct Nodes {
    /// Nodes per section (z, then y).
    counts: Vec<u32>,
    places: Vec<u16>,
    nodes: Vec<Node>,
    comparators: Vec<Comparator>,
}

fn identify_strip<W: SectionWorld>(world: &W, table: &BlockTable, x: i32) -> Result<Nodes, Refused> {
    let (_, height, depth) = world.size_in_sections();
    let mut out = Nodes::default();
    let mut found: Vec<(u16, u16)> = Vec::new();
    for (z, y) in (0..depth).flat_map(|z| (0..height).map(move |y| (z, y))) {
        let mut cells = [0u16; 4096];
        found.clear();
        if world.read_section(x, y, z, &mut cells) {
            for (i, &id) in cells.iter().enumerate() {
                if id != 0 && table.classes[id as usize] != Class::Nothing {
                    // the section is stored by y, z, x and numbered by x, y, z
                    let place = (i & 15) << 8 | (i >> 8) << 4 | (i >> 4 & 15);
                    found.push((place as u16, id));
                }
            }
            found.sort_unstable();
        }
        let before = out.nodes.len();
        for &(place, id) in &found {
            let i = place as i32;
            let pos = BlockPos::new(x << 4 | i >> 8, y << 4 | (i >> 4 & 15), z << 4 | (i & 15));
            if let Class::Refused(what) = table.classes[id as usize] {
                return Err(Refused::at(pos, what));
            }
            let Some((ty, state)) = identify_block(table.blocks[id as usize], pos, world) else {
                continue;
            };
            let mut node = Node {
                flags: if state.powered { flag::POWERED } else { 0 }
                    | if state.repeater_locked { flag::LOCKED } else { 0 },
                on: 0,
                side: 0,
                links: NO_LINKS,
            };
            node.flags |= match ty {
                NodeType::Repeater { delay, facing_diode } => {
                    assert!((1..=4).contains(&delay));
                    Kind::Repeater as u16
                        | (delay as u16 - 1) << flag::DELAY_SHIFT
                        | if facing_diode { flag::FACING_DIODE } else { 0 }
                }
                NodeType::Torch => Kind::Torch as u16,
                NodeType::Comparator { mode, far_input, facing_diode } => {
                    node.links = out.comparators.len() as u32;
                    out.comparators.push(Comparator {
                        rear: [0; 16],
                        side: [0; 16],
                        links: NO_LINKS,
                        output: state.output_strength,
                        far_input: far_input.unwrap_or(NO_FAR_INPUT),
                        subtract: mode == ComparatorMode::Subtract,
                    });
                    Kind::Comparator as u16 | if facing_diode { flag::FACING_DIODE } else { 0 }
                }
                NodeType::Lamp => Kind::Lamp as u16,
                NodeType::Trapdoor | NodeType::NoteBlock { .. } => Kind::Follower as u16,
                NodeType::Lever | NodeType::PressurePlate => Kind::Lever as u16,
                NodeType::Button => Kind::Button as u16,
                NodeType::Constant => {
                    node.on = state.output_strength;
                    Kind::Constant as u16
                }
                NodeType::Wire | NodeType::Observer | NodeType::Piston => {
                    unreachable!("sorted out by `classify`")
                }
            };
            out.nodes.push(node);
            out.places.push(place);
        }
        out.counts.push((out.nodes.len() - before) as u32);
    }
    Ok(out)
}

/// The blocks of 5 x 5 chunks around the one whose nodes are searched, over the whole height,
/// as an array of 128 x 128 columns in which every chunk has a fixed place (its coordinates
/// modulo 8). An input search stays within 20 blocks of its node: 2 to the dust, 15 along it,
/// and 3 around it.
struct Window {
    table: &'static BlockTable,
    cells: Vec<Cell<u16>>,
    height: i32,
    state: RedstoneState,
}

const WINDOW: i32 = 2;
const NOT_LOADED: i32 = -1 - WINDOW;

impl Window {
    fn new(table: &'static BlockTable, height: i32, parity: Parity) -> Window {
        Window {
            table,
            cells: vec![Cell::new(0); (height as usize * 16) << 14],
            height: height * 16,
            state: RedstoneState {
                parity,
                ..Default::default()
            },
        }
    }

    fn index(x: i32, y: i32, z: i32) -> usize {
        ((y as usize) << 14) | ((z & 127) << 7 | (x & 127)) as usize
    }

    /// Loads what is missing for searches from chunk (`x`, `z`), the strip's chunks taken in
    /// order. `loaded` is the last z loaded so far (`NOT_LOADED` in a new window).
    fn centre<W: SectionWorld>(&self, world: &W, x: i32, z: i32, loaded: &mut i32) {
        for cz in (*loaded + 1).max(z - WINDOW)..=z + WINDOW {
            for cx in x - WINDOW..=x + WINDOW {
                self.load(world, cx, cz);
            }
        }
        *loaded = z + WINDOW;
    }

    /// Loads chunk (`cx`, `cz`) into its place; outside the world there is air.
    fn load<W: SectionWorld>(&self, world: &W, cx: i32, cz: i32) {
        let (width, height, depth) = world.size_in_sections();
        let inside = (0..width).contains(&cx) && (0..depth).contains(&cz);
        for sy in 0..height {
            let mut cells = [0u16; 4096];
            if inside {
                world.read_section(cx, sy, cz, &mut cells);
            }
            for (row, ids) in cells.chunks_exact(16).enumerate() {
                let (y, z) = (row as i32 >> 4, row as i32 & 15);
                let at = Window::index(cx << 4, sy << 4 | y, cz << 4 | z);
                for (cell, &id) in self.cells[at..at + 16].iter().zip(ids) {
                    cell.set(id);
                }
            }
        }
    }
}

impl World for Window {
    fn get_block(&self, pos: BlockPos) -> Block {
        self.table.blocks[self.get_block_raw(pos) as usize]
    }

    fn get_block_raw(&self, pos: BlockPos) -> u32 {
        if pos.y < 0 || pos.y >= self.height {
            return 0;
        }
        self.cells[Window::index(pos.x, pos.y, pos.z)].get() as u32
    }

    fn redstone_state(&self) -> Option<&RedstoneState> {
        Some(&self.state)
    }

    fn set_block_raw(&mut self, _: BlockPos, _: u32) -> bool {
        unreachable!("the window is read only")
    }
    fn delete_block_entity(&mut self, _: BlockPos) {
        unreachable!("the window is read only")
    }
    fn get_block_entity(&self, _: BlockPos) -> Option<&BlockEntity> {
        unreachable!("the input search reads no block entities")
    }
    fn set_block_entity(&mut self, _: BlockPos, _: BlockEntity) {
        unreachable!("the window is read only")
    }
    fn get_chunk(&self, _: i32, _: i32) -> Option<&mchprs_world::storage::Chunk> {
        None
    }
    fn get_chunk_mut(&mut self, _: i32, _: i32) -> Option<&mut mchprs_world::storage::Chunk> {
        None
    }
    fn schedule_tick(&mut self, _: BlockPos, _: u32, _: TickPriority) {
        unreachable!("the window is read only")
    }
    fn pending_tick_at(&mut self, _: BlockPos) -> bool {
        false
    }
}

/// The inputs of a strip's nodes: per node its links (the source in the place of the target),
/// one node after the other, and how many it has.
#[derive(Default)]
struct Inputs {
    links: Vec<Link>,
    counts: Vec<u16>,
}

/// The numbered nodes, as far as the input search needs them.
struct Numbered<'a> {
    size: (i32, i32, i32),
    sections: &'a [u32],
    places: &'a [u16],
}

fn search_strip<W: SectionWorld>(
    world: &W,
    table: &'static BlockTable,
    numbered: &Numbered,
    x: i32,
) -> Result<Inputs, Refused> {
    let (_, height, depth) = numbered.size;
    let mut out = Inputs::default();
    let strip = section_index(numbered.size, x, 0, 0)..section_index(numbered.size, x + 1, 0, 0);
    if numbered.sections[strip.start] == numbered.sections[strip.end] {
        return Ok(out);
    }
    let window = Window::new(table, height, world.parity());
    // The searcher keeps blocks it has read. The window changes under it only where a chunk
    // takes the place of one that is out of reach, and it asks for blocks by their position.
    let mut searcher = Searcher::new(&window, None);
    let mut loaded = NOT_LOADED;
    for z in 0..depth {
        let first = section_index(numbered.size, x, 0, z);
        if numbered.sections[first] == numbered.sections[first + height as usize] {
            continue;
        }
        window.centre(world, x, z, &mut loaded);
        for y in 0..height {
            let section = first + y as usize;
            for node in numbered.sections[section]..numbered.sections[section + 1] {
                let i = numbered.places[node as usize] as i32;
                let pos = BlockPos::new(x << 4 | i >> 8, y << 4 | (i >> 4 & 15), z << 4 | (i & 15));
                searcher.links.clear();
                searcher.search_node(pos, window.get_block(pos));
                let before = out.links.len();
                let mut sides = 0;
                for found in &searcher.links {
                    // dust 15 blocks away has no power left (`passes::opt::clamp_weights`)
                    if found.link.ss >= 15 {
                        continue;
                    }
                    let from = found.source;
                    let section = section_index(numbered.size, from.x >> 4, from.y >> 4, from.z >> 4);
                    let source = find_node(numbered.sections, numbered.places, section, from)
                        .ok_or_else(|| Refused::at(from, "a power source it does not know"))?;
                    let side = found.link.ty == LinkType::Side;
                    sides += side as usize;
                    out.links.push(Link::new(source as u32, side, found.link.ss));
                }
                let count = out.links.len() - before;
                if sides > 255 || count - sides > 255 {
                    return Err(Refused::at(pos, "a component with more than 255 inputs"));
                }
                out.counts.push(count as u16);
            }
        }
    }
    Ok(out)
}

/// The dust of a strip that `select` picks, each with what powers it: positions, their number of
/// links and the links.
type Dust = (Vec<(BlockPos, u32)>, Vec<Link>);

fn dust_strip<W: SectionWorld>(
    world: &W,
    table: &'static BlockTable,
    numbered: &Numbered,
    x: i32,
    select: &(impl Fn(BlockPos) -> bool + Sync),
) -> Result<Dust, Refused> {
    let (_, height, depth) = numbered.size;
    let window = Window::new(table, height, world.parity());
    let mut searcher = Searcher::new(&window, None);
    let (mut dust, mut links) = (Vec::new(), Vec::new());
    let mut loaded = NOT_LOADED;
    for (z, y) in (0..depth).flat_map(|z| (0..height).map(move |y| (z, y))) {
        let mut cells = [0u16; 4096];
        if !world.read_section(x, y, z, &mut cells) {
            continue;
        }
        for (i, &id) in cells.iter().enumerate() {
            let block = table.blocks[id as usize];
            let i = i as i32;
            let pos = BlockPos::new(x << 4 | (i & 15), y << 4 | i >> 8, z << 4 | (i >> 4 & 15));
            if !matches!(block, Block::RedstoneWire(_)) || !select(pos) {
                continue;
            }
            window.centre(world, x, z, &mut loaded);
            searcher.links.clear();
            searcher.search_node(pos, block);
            let before = links.len();
            for found in searcher.links.iter().filter(|f| f.link.ss < 15) {
                let from = found.source;
                let section = section_index(numbered.size, from.x >> 4, from.y >> 4, from.z >> 4);
                let source = find_node(numbered.sections, numbered.places, section, from)
                    .ok_or_else(|| Refused::at(from, "a power source it does not know"))?;
                links.push(Link::new(source as u32, false, found.link.ss));
            }
            dust.push((pos, (links.len() - before) as u32));
        }
    }
    Ok((dust, links))
}

/// Runs `job` for every strip on `threads` threads and returns the results in order.
fn strips<T: Send>(
    count: usize,
    threads: usize,
    job: impl Fn(i32) -> Result<T, Refused> + Sync,
) -> Result<Vec<T>, Refused> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<T, Refused>>>> = Mutex::new((0..count).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads.min(count) {
            scope.spawn(|| loop {
                let x = next.fetch_add(1, Ordering::Relaxed);
                if x >= count {
                    return;
                }
                let result = job(x as i32);
                if result.is_err() {
                    next.store(count, Ordering::Relaxed);
                }
                results.lock().unwrap()[x] = Some(result);
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    if let Some(at) = results.iter().position(|r| matches!(r, Some(Err(_)))) {
        return Err(results.swap_remove(at).unwrap().err().unwrap());
    }
    Ok(results.into_iter().map(|r| r.unwrap().ok().unwrap()).collect())
}

/// Joins the parts, freeing each as it goes.
fn join<T, P>(parts: &mut [P], part: impl Fn(&mut P) -> &mut Vec<T>) -> Vec<T> {
    let len = parts.iter_mut().map(|p| part(p).len()).sum();
    let mut all = Vec::with_capacity(len);
    for p in parts {
        all.append(&mut std::mem::take(part(p)));
    }
    all
}

static TABLE: std::sync::LazyLock<BlockTable> = std::sync::LazyLock::new(BlockTable::new);

fn thread_count(threads: usize) -> usize {
    match threads {
        0 => std::thread::available_parallelism().map_or(1, |n| n.get()),
        n => n,
    }
}

pub(super) fn compile<W: SectionWorld>(
    world: &W,
    ticks: &[TickEntry],
    options: Options,
) -> Result<FoldedSim, Refused> {
    let table = &*TABLE;
    let size = world.size_in_sections();
    let width = size.0 as usize;
    let threads = thread_count(options.threads);
    if world.parity().torch_burnout {
        return Err(Refused {
            pos: None,
            what: "a world whose torches burn out (Parity::torch_burnout)".into(),
        });
    }

    let start = std::time::Instant::now();
    let mut parts = strips(width, threads, |x| identify_strip(world, table, x))?;
    let mut comparators = 0;
    for part in &mut parts {
        for node in &mut part.nodes {
            if Kind::of(node.flags) == Kind::Comparator {
                node.links += comparators;
            }
        }
        comparators += part.comparators.len() as u32;
    }
    let mut sections = Vec::with_capacity(width * size.1 as usize * size.2 as usize + 1);
    let mut count = 0usize;
    for part in &parts {
        for &n in &part.counts {
            sections.push(count as u32);
            count += n as usize;
        }
    }
    sections.push(count as u32);
    if count > MAX_NODES {
        return Err(Refused {
            pos: None,
            what: format!("{count} components (at most {MAX_NODES})"),
        });
    }
    let places = join(&mut parts, |p| &mut p.places);
    let nodes = join(&mut parts, |p| &mut p.nodes);
    let comparators = join(&mut parts, |p| &mut p.comparators);
    drop(parts);
    tracing::trace!("folded: {} nodes identified in {:?}", count, start.elapsed());

    let start = std::time::Instant::now();
    let numbered = Numbered {
        size,
        sections: &sections,
        places: &places,
    };
    let mut inputs = strips(width, threads, |x| search_strip(world, table, &numbered, x))?;
    let counts = join(&mut inputs, |i| &mut i.counts);
    let inputs = join(&mut inputs, |i| &mut i.links);
    tracing::trace!("folded: {} links found in {:?}", inputs.len(), start.elapsed());

    let start = std::time::Instant::now();
    let mut guide = Vec::with_capacity(count.div_ceil(GUIDE));
    for (section, bounds) in sections.windows(2).enumerate() {
        // the nodes of this section that are a multiple of GUIDE
        while guide.len() * GUIDE < bounds[1] as usize {
            guide.push(section as u32);
        }
    }
    let mut sim = FoldedSim {
        size,
        sections,
        guide,
        places,
        nodes,
        links: Vec::new(),
        comparators,
        wheel: Wheel::default(),
        now: 0,
        pending: 0,
        ticks_run: 0,
        torch_offs: None,
        watched: FxHashMap::default(),
        feeds: Vec::new(),
        stale: 0,
    };
    sim.count_inputs(&inputs, &counts);
    sim.links = turn_around(
        &mut sim.nodes,
        &mut sim.comparators,
        &inputs,
        &counts,
        options.reverse_kinds,
    );
    drop((inputs, counts));
    for entry in ticks {
        if let Some(node) = sim.node_at(entry.pos) {
            sim.schedule(node, entry.ticks_left as usize, entry.tick_priority);
        }
    }
    sim.stale = (0..sim.nodes.len()).filter(|&n| sim.is_stale(n)).count();
    tracing::trace!("folded: links turned around in {:?}", start.elapsed());
    Ok(sim)
}

impl FoldedSim {
    /// Watches all the dust that `select` picks (see [`FoldedSim::watch`], which is for a few
    /// positions) on `threads` threads (0: all of the machine's). `world` is the compiled one.
    pub fn watch_dust<W: SectionWorld>(
        &mut self,
        world: &W,
        threads: usize,
        select: impl Fn(BlockPos) -> bool + Sync,
    ) -> Result<(), Refused> {
        let numbered = Numbered {
            size: self.size,
            sections: &self.sections,
            places: &self.places,
        };
        let parts = strips(self.size.0 as usize, thread_count(threads), |x| {
            dust_strip(world, &TABLE, &numbered, x, &select)
        })?;
        self.watched.reserve(parts.iter().map(|p| p.0.len()).sum());
        self.feeds.reserve_exact(parts.iter().map(|p| p.1.len()).sum());
        for (dust, links) in parts {
            let mut at = 0;
            for (pos, count) in dust {
                let own = at..at + count as usize;
                at = own.end;
                if self.watched.contains_key(&pos) {
                    continue;
                }
                let first = self.feeds.len();
                self.feeds.extend_from_slice(&links[own]);
                let first = close_links(&mut self.feeds, first);
                self.watched.insert(pos, first);
            }
        }
        Ok(())
    }

    pub(super) fn snapshot_strips(
        &self,
        world: &SparseWorld,
        threads: usize,
    ) -> Result<SparseWorld, Refused> {
        let table = &*TABLE;
        let (_, height, depth) = self.size;
        // every state a block of this world can be in, and per block state the place of its
        // variants in the new palette: by level (dust), powered and locked (a repeater), powered
        let mut palette = vec![0u32];
        let mut variants: FxHashMap<u16, [u16; 16]> = FxHashMap::default();
        for &id in world.palette() {
            let block = table.blocks[id as usize];
            let mut places = [0u16; 16];
            for (i, place) in places.iter_mut().enumerate() {
                let id = with_state(block, i as u8).get_id();
                let at = palette.iter().position(|&p| p == id).unwrap_or_else(|| {
                    palette.push(id);
                    palette.len() - 1
                });
                *place = at as u16;
            }
            variants.insert(id as u16, places);
        }
        let mut new = SparseWorld::new(self.size.0, height, depth, palette);
        new.redstone = world.redstone.clone();
        new.copy_entities(world);
        let new = Mutex::new(new);
        strips(self.size.0 as usize, thread_count(threads), |x| {
            let window = Window::new(table, height, world.parity());
            let mut searcher = Searcher::new(&window, None);
            let mut loaded = NOT_LOADED;
            for z in 0..depth {
                let mut column: Vec<(i32, [u16; 256])> = Vec::new();
                for y in 0..height {
                    let mut cells = [0u16; 4096];
                    if !world.read_section(x, y, z, &mut cells) {
                        continue;
                    }
                    for (i, cell) in cells.iter_mut().enumerate().filter(|(_, c)| **c != 0) {
                        let i = i as i32;
                        let pos = BlockPos::new(x << 4 | (i & 15), y << 4 | i >> 8, z << 4 | (i >> 4 & 15));
                        let places = variants.get(cell).ok_or_else(|| {
                            Refused::at(pos, "a block that is not in its world's palette")
                        })?;
                        let block = table.blocks[*cell as usize];
                        let variant = if let Block::RedstoneWire(_) = block {
                            window.centre(world, x, z, &mut loaded);
                            searcher.links.clear();
                            searcher.search_node(pos, block);
                            let mut level = 0;
                            for found in &searcher.links {
                                let source = self
                                    .node_at(found.source)
                                    .ok_or_else(|| Refused::at(found.source, "a power source it does not know"))?;
                                level = level.max(self.strength(source).saturating_sub(found.link.ss));
                            }
                            level
                        } else if table.classes[*cell as usize] == Class::Component
                            && let Some(state) = self.state(pos)
                        {
                            state.powered as u8 | (state.locked as u8) << 1
                        } else {
                            0
                        };
                        *cell = places[variant as usize];
                    }
                    for (dy, layer) in cells.chunks_exact(256).enumerate() {
                        if layer.iter().any(|&c| c != 0) {
                            column.push((y << 4 | dy as i32, layer.try_into().unwrap()));
                        }
                    }
                }
                let mut new = new.lock().unwrap();
                for (y, cells) in &column {
                    new.set_layer(x, *y, z, cells);
                }
            }
            Ok(())
        })?;
        let mut new = new.into_inner().unwrap();
        for node in 0..self.nodes.len() {
            if Kind::of(self.nodes[node].flags) == Kind::Comparator {
                new.set_block_entity(
                    self.pos_of(node),
                    BlockEntity::Comparator {
                        output_strength: self.strength(node),
                    },
                );
            }
        }
        Ok(new)
    }

    /// Sets every node's input counts from the states of its sources.
    fn count_inputs(&mut self, inputs: &[Link], counts: &[u16]) {
        let mut at = 0;
        for (node, &count) in counts.iter().enumerate() {
            for link in &inputs[at..at + count as usize] {
                let strength = self.strength(link.node()).saturating_sub(link.distance());
                if strength == 0 {
                    continue;
                }
                let n = &mut self.nodes[node];
                if Kind::of(n.flags) == Kind::Comparator {
                    let c = &mut self.comparators[n.links as usize];
                    let counts = if link.side() { &mut c.side } else { &mut c.rear };
                    counts[strength as usize] += 1;
                } else if link.side() {
                    n.side += 1;
                } else {
                    n.on += 1;
                }
            }
            at += count as usize;
        }
    }

    /// Whether an update would change the node or give it a tick it does not have.
    fn is_stale(&self, index: usize) -> bool {
        let node = &self.nodes[index];
        let powered = node.flags & flag::POWERED != 0;
        let pending = node.flags & flag::PENDING != 0;
        match Kind::of(node.flags) {
            Kind::Repeater => {
                let locked = node.side != 0;
                (node.flags & flag::LOCKED != 0) != locked
                    || !locked && !pending && powered != (node.on != 0)
            }
            Kind::Torch => !pending && powered == (node.on != 0),
            Kind::Comparator => {
                let c = &self.comparators[node.links as usize];
                !pending && c.output != c.compute()
            }
            Kind::Lamp => !pending && powered != (node.on != 0),
            Kind::Follower => powered != (node.on != 0),
            Kind::Lever | Kind::Button | Kind::Constant => false,
        }
    }
}

fn links_of<'a>(nodes: &'a mut [Node], comparators: &'a mut [Comparator], node: usize) -> &'a mut u32 {
    let node = &mut nodes[node];
    if Kind::of(node.flags) == Kind::Comparator {
        &mut comparators[node.links as usize].links
    } else {
        &mut node.links
    }
}

/// From every node's inputs to every node's targets, in the order a node updates them: by
/// kind, then by number, then as found.
fn turn_around(
    nodes: &mut [Node],
    comparators: &mut [Comparator],
    inputs: &[Link],
    counts: &[u16],
    reverse_kinds: bool,
) -> Vec<Link> {
    // `links` counts a node's targets, then says where the next one goes
    for node in 0..nodes.len() {
        *links_of(nodes, comparators, node) = 0;
    }
    // a constant never changes: it tells nobody
    let changes = |nodes: &[Node], link: &Link| Kind::of(nodes[link.node()].flags) != Kind::Constant;
    for link in inputs {
        if changes(nodes, link) {
            *links_of(nodes, comparators, link.node()) += 1;
        }
    }
    let mut total = 0u32;
    for node in 0..nodes.len() {
        let slot = links_of(nodes, comparators, node);
        let first = total;
        total = total.checked_add(*slot).expect("over 4 billion links");
        *slot = first;
    }
    let mut links = vec![Link(0); total as usize];
    let mut at = 0;
    for (target, &count) in counts.iter().enumerate() {
        for link in &inputs[at..at + count as usize] {
            if changes(nodes, link) {
                let slot = links_of(nodes, comparators, link.node());
                links[*slot as usize] = Link::new(target as u32, link.side(), link.distance());
                *slot += 1;
            }
        }
        at += count as usize;
    }
    // now `links` is where the node's targets end: where the next node's start
    let mut first = 0u32;
    for node in 0..nodes.len() {
        let slot = links_of(nodes, comparators, node);
        let end = *slot;
        *slot = if first == end { NO_LINKS } else { first };
        if first != end {
            let own = &mut links[first as usize..end as usize];
            if own.len() > 1 {
                let kind = |l: &Link| Kind::of(nodes[l.node()].flags) as i16;
                own.sort_by_key(|l| if reverse_kinds { -kind(l) } else { kind(l) });
            }
            own.last_mut().unwrap().0 |= Link::LAST;
        }
        first = end;
    }
    links
}
