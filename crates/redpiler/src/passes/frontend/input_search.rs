//! # [`InputSearch`]
//!
//! This pass populates the graph with edges.
//! This pass is *mandatory*. Without it, there would be no links between nodes.

use crate::compile_graph::{CompileGraph, CompileLink, LinkType, NodeIdx};
use crate::passes::{AnalysisInfos, Pass};
use crate::{CompilerInput, CompilerOptions};
use mchprs_blocks::blocks::{Block, LeverFace};
use mchprs_blocks::{BlockDirection, BlockFace, BlockPos};
use mchprs_redstone::{self, comparator, wire};
use mchprs_world::World;
use rustc_hash::{FxHashMap, FxHashSet};

pub struct InputSearch;

impl<W: World> Pass<W> for InputSearch {
    fn run_pass(
        &self,
        graph: &mut CompileGraph,
        _: &CompilerOptions,
        input: &CompilerInput<'_, W>,
        _: &mut AnalysisInfos,
    ) {
        let mut pos_map = FxHashMap::default();
        for id in graph.node_indices() {
            for (pos, _) in &graph[id].block {
                pos_map.insert(*pos, id);
            }
        }
        let mut searcher = Searcher::new(input.world, None);
        for i in 0..graph.node_bound() {
            let idx = NodeIdx::new(i);
            if !graph.contains_node(idx) {
                continue;
            }
            let Some((pos, id)) = graph[idx].block.first().copied() else {
                continue;
            };
            searcher.links.clear();
            searcher.search_node(pos, Block::from_id(id));
            for found in searcher.links.drain(..) {
                match pos_map.get(&found.source) {
                    Some(&source) => {
                        graph.add_edge(source, idx, found.link);
                    }
                    None if found.link.ty == LinkType::Observe => {}
                    None => panic!("no node for the power source at {}", found.source),
                }
            }
        }
    }

    fn status_message(&self) -> &'static str {
        "Searching for links"
    }

    fn driver_key(&self) -> &'static str {
        "input-search"
    }
}

/// Querying blocks from the world may be expensive, so we save recently
/// queried blocks in a cache to reduce the number of times we query the world.
struct BlockLookupCache<'world, W: World> {
    world: &'world W,
    // It's not really that complex
    #[allow(clippy::type_complexity)]
    cache: [[[Option<(Block, BlockPos)>; 16]; 16]; 16],
}

impl<'world, W: World> BlockLookupCache<'world, W> {
    pub fn new(world: &'world W) -> Self {
        Self {
            world,
            cache: Default::default(),
        }
    }

    fn get_block(&mut self, pos: BlockPos) -> Block {
        let cache_x = pos.x as usize % 16;
        let cache_y = pos.y as usize % 16;
        let cache_z = pos.z as usize % 16;
        let cache_entry = &mut self.cache[cache_x][cache_y][cache_z];
        match cache_entry {
            Some((block, block_pos)) if *block_pos == pos => *block,
            _ => {
                let block = self.world.get_block(pos);
                *cache_entry = Some((block, pos));
                block
            }
        }
    }
}

/// A link found by [`Searcher`]: the source block's position and the link into the searched
/// node.
#[derive(Debug, Clone, Copy)]
pub struct FoundLink {
    pub source: BlockPos,
    pub link: CompileLink,
}

/// Finds the inputs of one node at a time. Redpiler's frontend uses it for every node; the
/// direct backend uses it again at run time when pistons change blocks a node reads.
pub struct Searcher<'a, W: World> {
    world: &'a W,
    /// `Parity::no_stacked_dust`: dust does not conduct to dust directly above or below.
    no_stacked_dust: bool,
    block_lookup_cache: BlockLookupCache<'a, W>,
    /// Record the reads of these positions in `reads`.
    watch: Option<&'a FxHashSet<BlockPos>>,
    /// Watched positions the searches read (may repeat).
    pub reads: Vec<BlockPos>,
    /// Links found so far.
    pub links: Vec<FoundLink>,
}

impl<'a, W: World> Searcher<'a, W> {
    pub fn new(world: &'a W, watch: Option<&'a FxHashSet<BlockPos>>) -> Searcher<'a, W> {
        Searcher {
            world,
            no_stacked_dust: world.parity().no_stacked_dust,
            block_lookup_cache: BlockLookupCache::new(world),
            watch,
            reads: Vec::new(),
            links: Vec::new(),
        }
    }

    fn get_block(&mut self, pos: BlockPos) -> Block {
        if let Some(watch) = self.watch
            && watch.contains(&pos)
        {
            self.reads.push(pos);
        }
        self.block_lookup_cache.get_block(pos)
    }

    /// Dust's shape depends on the blocks within 2 of it: record those.
    /// Records the positions the shape of the dust at `pos` depends on
    /// (`wire::get_regulated_sides`): its four sides, the blocks above and below them, and
    /// the block above it.
    fn read_dust_shape(&mut self, pos: BlockPos) {
        if let Some(watch) = self.watch {
            let up = pos.offset(BlockFace::Top);
            if watch.contains(&up) {
                self.reads.push(up);
            }
            for dir in [
                BlockFace::North,
                BlockFace::South,
                BlockFace::East,
                BlockFace::West,
            ] {
                let side = pos.offset(dir);
                for p in [
                    side,
                    side.offset(BlockFace::Top),
                    side.offset(BlockFace::Bottom),
                ] {
                    if watch.contains(&p) {
                        self.reads.push(p);
                    }
                }
            }
        }
    }

    fn add_link(&mut self, source: BlockPos, link: CompileLink) {
        self.links.push(FoundLink { source, link });
    }

    // unfortunate
    #[allow(clippy::too_many_arguments)]
    fn get_redstone_links(
        &mut self,
        block: Block,
        side: BlockFace,
        pos: BlockPos,
        link_ty: LinkType,
        distance: u8,
        search_wire: bool,
    ) {
        if block.is_solid() {
            for side in &BlockFace::values() {
                let pos = pos.offset(*side);
                let block = self.get_block(pos);
                if provides_strong_power(block, *side) {
                    self.add_link(pos, CompileLink::new(link_ty, distance));
                }

                if let Block::RedstoneWire(wire) = block {
                    if !search_wire {
                        continue;
                    }
                    match side {
                        BlockFace::Top => {
                            self.search_wire(pos, link_ty, distance);
                        }
                        BlockFace::Bottom => {}
                        _ => {
                            let direction = side.unwrap_direction();
                            self.read_dust_shape(pos);
                            if search_wire
                                && !wire::get_current_side(
                                    wire::get_regulated_sides(wire, self.world, pos),
                                    direction.opposite(),
                                )
                                .is_none()
                            {
                                self.search_wire(pos, link_ty, distance);
                            }
                        }
                    }
                }
            }
        } else if provides_weak_power(block, side) {
            self.add_link(pos, CompileLink::new(link_ty, distance));
        } else if let Block::RedstoneWire(wire) = block {
            match side {
                BlockFace::Top => self.search_wire(pos, link_ty, distance),
                BlockFace::Bottom => {}
                _ => {
                    let direction = side.unwrap_direction();
                    self.read_dust_shape(pos);
                    if search_wire
                        && !wire::get_current_side(
                            wire::get_regulated_sides(wire, self.world, pos),
                            direction.opposite(),
                        )
                        .is_none()
                    {
                        self.search_wire(pos, link_ty, distance);
                    }
                }
            }
        }
    }

    fn search_wire(&mut self, root_pos: BlockPos, link_ty: LinkType, initial_distance: u8) {
        let mut discovered = vec![(root_pos, initial_distance)];

        // Linear search has better runtime performance than any other lookup when there are
        // only a few elements, which is most of the time.
        let has_been_discovered =
            |discovered: &[_], new_pos| discovered.iter().any(|(pos, _)| *pos == new_pos);

        let mut idx = 0;
        while idx < discovered.len() {
            let (pos, distance) = discovered[idx];
            idx += 1;

            // We can stop looking once we've reached the max ss of a wire.
            // This also prevents overflowing the distance past 255.
            if distance > 15 {
                continue;
            }

            // The block above the wire. If it's solid, we can't connect up diagonally
            let up_pos = pos.offset(BlockFace::Top);
            let up_block = self.get_block(up_pos);

            for side in &BlockFace::values() {
                let neighbor_pos = pos.offset(*side);
                let neighbor = self.get_block(neighbor_pos);

                if self.no_stacked_dust && !side.is_horizontal() && is_wire(neighbor) {
                    continue;
                }

                self.get_redstone_links(neighbor, *side, neighbor_pos, link_ty, distance, false);

                if is_wire(neighbor) && !has_been_discovered(&discovered, neighbor_pos) {
                    discovered.push((neighbor_pos, distance + 1));
                }

                if side.is_horizontal() {
                    if !up_block.is_solid() && !neighbor.is_transparent() {
                        let neighbor_up_pos = neighbor_pos.offset(BlockFace::Top);
                        if is_wire(self.get_block(neighbor_up_pos))
                            && !has_been_discovered(&discovered, neighbor_up_pos)
                        {
                            discovered.push((neighbor_up_pos, distance + 1));
                        }
                    }

                    if !neighbor.is_solid() {
                        let neighbor_down_pos = neighbor_pos.offset(BlockFace::Bottom);
                        if is_wire(self.get_block(neighbor_down_pos))
                            && !has_been_discovered(&discovered, neighbor_down_pos)
                        {
                            discovered.push((neighbor_down_pos, distance + 1));
                        }
                    }
                }
            }
        }
    }

    fn search_diode_inputs(&mut self, pos: BlockPos, facing: BlockDirection) {
        let input_pos = pos.offset(facing.block_face());
        let input_block = self.get_block(input_pos);
        self.get_redstone_links(
            input_block,
            facing.block_face(),
            input_pos,
            LinkType::Default,
            0,
            true,
        )
    }

    fn search_repeater_side(&mut self, pos: BlockPos, side: BlockDirection) {
        let side_pos = pos.offset(side.block_face());
        let side_block = self.get_block(side_pos);
        if mchprs_redstone::is_diode(side_block)
            && provides_weak_power(side_block, side.block_face())
        {
            self.add_link(side_pos, CompileLink::side(0));
        }
    }

    fn search_comparator_side(&mut self, pos: BlockPos, side: BlockDirection) {
        let side_pos = pos.offset(side.block_face());
        let side_block = self.get_block(side_pos);
        if ((mchprs_redstone::is_diode(side_block) || matches!(side_block, Block::Observer { .. }))
            && provides_weak_power(side_block, side.block_face()))
            || matches!(side_block, Block::RedstoneBlock)
        {
            self.add_link(side_pos, CompileLink::side(0));
        } else if matches!(side_block, Block::RedstoneWire { .. }) {
            self.search_wire(side_pos, LinkType::Side, 0)
        }
    }

    /// Links for what powers the block at `pos` from its `face` side (as a lamp at `pos`
    /// would see it).
    fn search_side(&mut self, pos: BlockPos, face: BlockFace) {
        let neighbor_pos = pos.offset(face);
        let neighbor_block = self.get_block(neighbor_pos);
        self.get_redstone_links(
            neighbor_block,
            face,
            neighbor_pos,
            LinkType::Default,
            0,
            true,
        );
    }

    pub fn search_node(&mut self, pos: BlockPos, block: Block) {
        match block {
            Block::RedstoneTorch { .. } => {
                let bottom_pos = pos.offset(BlockFace::Bottom);
                let bottom_block = self.get_block(bottom_pos);
                self.get_redstone_links(
                    bottom_block,
                    BlockFace::Top,
                    bottom_pos,
                    LinkType::Default,
                    0,
                    true,
                );
            }
            Block::RedstoneWallTorch { facing, .. } => {
                let wall_pos = pos.offset(facing.opposite().block_face());
                let wall_block = self.get_block(wall_pos);
                self.get_redstone_links(
                    wall_block,
                    facing.opposite().block_face(),
                    wall_pos,
                    LinkType::Default,
                    0,
                    true,
                );
            }
            Block::Comparator(comparator) => {
                let facing = comparator.facing;
                // Read for the far input and the tick priority (see `identify_block`).
                self.get_block(pos.offset(facing.block_face()).offset(facing.block_face()));
                self.get_block(pos.offset(facing.opposite().block_face()));

                self.search_comparator_side(pos, facing.rotate());
                self.search_comparator_side(pos, facing.rotate_ccw());

                let input_pos = pos.offset(facing.block_face());
                let input_block = self.get_block(input_pos);
                if comparator::has_override(input_block) {
                    self.add_link(input_pos, CompileLink::default(0));
                } else {
                    self.search_diode_inputs(pos, facing);
                }
            }
            Block::Repeater(repeater) => {
                let facing = repeater.facing;
                // Read for the tick priority (see `identify_block`).
                self.get_block(pos.offset(facing.opposite().block_face()));

                self.search_diode_inputs(pos, facing);
                self.search_repeater_side(pos, facing.rotate());
                self.search_repeater_side(pos, facing.rotate_ccw());
            }
            Block::RedstoneWire { .. } => {
                self.search_wire(pos, LinkType::Default, 0);
            }
            Block::Observer { facing, .. } => {
                // The observer watches the block it faces. The caller drops the link if no
                // node is there: such a block only changes when a piston moves it, and the
                // backend tells observers about those changes itself.
                let watched = facing.offset_pos(pos, 1);
                self.get_block(watched);
                self.add_link(watched, CompileLink::new(LinkType::Observe, 0));
            }
            Block::Piston { facing, .. } | Block::StickyPiston { facing, .. } => {
                // Any neighbour but the one in front of the face powers a piston, and through
                // quasi-connectivity so does anything that would power the block above it.
                let above = pos.offset(BlockFace::Top);
                for face in BlockFace::values() {
                    if face != facing.block_face() {
                        self.search_side(pos, face);
                    }
                    if face != BlockFace::Bottom {
                        self.search_side(above, face);
                    }
                }
            }
            Block::RedstoneLamp { .. } | Block::IronTrapdoor { .. } | Block::NoteBlock { .. } => {
                for face in &BlockFace::values() {
                    let neighbor_pos = pos.offset(*face);
                    let neighbor_block = self.get_block(neighbor_pos);
                    self.get_redstone_links(
                        neighbor_block,
                        *face,
                        neighbor_pos,
                        LinkType::Default,
                        0,
                        true,
                    );
                }
            }
            _ => {}
        }
    }
}

fn is_wire(block: Block) -> bool {
    matches!(block, Block::RedstoneWire { .. })
}

/// Returns `true` if the given block provides either weak or strong power to the given side.
/// Note that `side` is the side of the block receiving power, not the side of the block providing power.
fn provides_weak_power(block: Block, side: BlockFace) -> bool {
    if block.clone().get_pressure_plate_powered().is_some() {
        return true;
    }
    match block {
        Block::RedstoneTorch { .. } => side != BlockFace::Top,
        Block::RedstoneWallTorch { facing, .. } => facing.block_face() != side,
        Block::RedstoneBlock => true,
        Block::Lever { .. } => true,
        Block::StoneButton { .. } => true,
        Block::Repeater(repeater) => repeater.facing.block_face() == side,
        Block::Comparator(comparator) => comparator.facing.block_face() == side,
        Block::Observer { facing, .. } => facing.block_face() == side,
        _ => false,
    }
}

/// Returns `true` if the given block provides strong power to the given side.
/// Note that `side` is the side of the block receiving power, not the side of the block providing power.
fn provides_strong_power(block: Block, side: BlockFace) -> bool {
    if block.clone().get_pressure_plate_powered().is_some() && side == BlockFace::Top {
        return true;
    }
    match block {
        Block::RedstoneTorch { .. } if side == BlockFace::Bottom => true,
        Block::RedstoneWallTorch { .. } if side == BlockFace::Bottom => true,
        Block::Lever { face, facing, .. } => match side {
            BlockFace::Top => face == LeverFace::Floor,
            BlockFace::Bottom => face == LeverFace::Ceiling,
            _ => face == LeverFace::Wall && facing == side.unwrap_direction(),
        },
        Block::StoneButton { face, facing, .. } => match side {
            BlockFace::Top => face == LeverFace::Floor,
            BlockFace::Bottom => face == LeverFace::Ceiling,
            _ => face == LeverFace::Wall && facing == side.unwrap_direction(),
        },
        Block::Repeater(repeater) => repeater.facing.block_face() == side,
        Block::Comparator(comparator) => comparator.facing.block_face() == side,
        Block::Observer { facing, .. } => facing.block_face() == side,
        _ => false,
    }
}
