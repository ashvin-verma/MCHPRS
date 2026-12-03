//! Which pistons redpiler can run (PARITY.md, section 5).
//!
//! Redpiler runs pistons with the interpreted piston code (`mchprs_redstone::piston`) on its own
//! copy of the blocks around them, in step with its graph, game tick by game tick. This module
//! decides at compile time which pistons it can run that way, and refuses the rest.
//!
//! **Actuators.** A piston whose moves provably cannot change any compiled node only needs its
//! power: the graph gives it, and the piston code does the rest. The proof is conservative:
//!
//! 1. *No quasi-connectivity or BUD dependence.* Nothing that can give power sits around the
//!    block above the piston (a solid block there with a power source beside it counts too).
//!    The piston's power then only depends on its direct neighbours, and every change of those
//!    also gives the piston a block update, so it reacts when its power changes, like a lamp.
//!    A piston must also start consistent: powered exactly when extended (or stuck).
//! 2. *Nothing the move touches is compiled.* The sweep (the positions the piston can ever
//!    change: head, pushed blocks, the space beyond, the pulled block) holds no redstone
//!    component, and neither does any position next to it (except the piston itself). No
//!    comparator reads a sweep position through a block.
//! 3. *Nothing observes the move.* No observer faces the piston or a sweep position.
//!
//! Pistons may not move other pistons, and two pistons' lines may not overlap.

use mchprs_blocks::blocks::Block;
use mchprs_blocks::{BlockFace, BlockFacing, BlockPos};
use mchprs_redstone::comparator;
use mchprs_redstone::piston::{self, Response};
use mchprs_world::World;
use rustc_hash::{FxHashMap, FxHashSet};

/// How redpiler runs an accepted piston.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// Moves cannot change the graph: the piston reacts to changes of its power.
    Actuator,
}

#[derive(Debug, Clone)]
pub struct PistonSite {
    pub pos: BlockPos,
    pub facing: BlockFacing,
    pub sticky: bool,
    pub tier: Tier,
    /// Every position the piston can change, the base excluded.
    pub sweep: Vec<BlockPos>,
}

/// The pistons of a compile region.
#[derive(Debug, Clone, Default)]
pub struct PistonPlan {
    pub sites: Vec<PistonSite>,
}

impl PistonPlan {
    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    /// The box around everything the pistons can touch or read (2 blocks of margin).
    pub fn reach_box(&self) -> Option<(BlockPos, BlockPos)> {
        let mut it = self
            .sites
            .iter()
            .flat_map(|s| std::iter::once(s.pos).chain(s.sweep.iter().copied()));
        let first = it.next()?;
        let (mut lo, mut hi) = (first, first);
        for p in it {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let m = BlockPos::new(3, 3, 3);
        Some((lo - m, hi + m))
    }
}

/// Why a block makes the region uncompilable, for the error message.
pub type Refusal = (BlockPos, &'static str);

fn neighbors(pos: BlockPos) -> impl Iterator<Item = BlockPos> {
    BlockFace::values().into_iter().map(move |f| pos.offset(f))
}

fn opposite(face: BlockFace) -> BlockFace {
    match face {
        BlockFace::Top => BlockFace::Bottom,
        BlockFace::Bottom => BlockFace::Top,
        BlockFace::North => BlockFace::South,
        BlockFace::South => BlockFace::North,
        BlockFace::East => BlockFace::West,
        BlockFace::West => BlockFace::East,
    }
}

/// A block that redpiler compiles, or that otherwise takes part in redstone: anything next to
/// a block a piston moves must not be one of these.
pub fn is_component(block: Block) -> bool {
    block.clone().get_pressure_plate_powered().is_some()
        || comparator::has_override(block)
        || matches!(
            block,
            Block::RedstoneWire(_)
                | Block::RedstoneTorch { .. }
                | Block::RedstoneWallTorch { .. }
                | Block::Repeater(_)
                | Block::Comparator(_)
                | Block::Lever { .. }
                | Block::StoneButton { .. }
                | Block::RedstoneLamp { .. }
                | Block::IronTrapdoor { .. }
                | Block::NoteBlock { .. }
                | Block::Observer { .. }
                | Block::RedstoneBlock
                | Block::Target { .. }
                | Block::TripwireHook { .. }
                | Block::Piston { .. }
                | Block::StickyPiston { .. }
                | Block::PistonHead { .. }
                | Block::MovingPiston { .. }
        )
}

/// A block that can give power (in some state).
pub fn can_power(block: Block) -> bool {
    block.clone().get_pressure_plate_powered().is_some()
        || matches!(
            block,
            Block::RedstoneWire(_)
                | Block::RedstoneTorch { .. }
                | Block::RedstoneWallTorch { .. }
                | Block::Repeater(_)
                | Block::Comparator(_)
                | Block::Lever { .. }
                | Block::StoneButton { .. }
                | Block::Observer { .. }
                | Block::RedstoneBlock
        )
}

/// The line in front of a piston: the positions its moves can change (`sweep`) and the
/// positions whose blocks decide those moves (`line`, a superset that includes the block that
/// stops it).
///
/// Only the first run of blocks in front of a retracted piston is ever pushed, and only once:
/// after it, the space in front of the head is empty, so later pushes move the head alone or,
/// for a sticky piston, the one block it pulled back.
fn line_of(
    world: &impl World,
    pos: BlockPos,
    facing: BlockFacing,
    sticky: bool,
    extended: bool,
) -> (Vec<BlockPos>, Vec<BlockPos>) {
    let at = |k: i32| facing.offset_pos(pos, k);
    if extended {
        let front = at(2);
        let pullable = sticky
            && !matches!(world.get_block(front), Block::Air)
            && piston::response_at(world, front, facing.opposite()) == Response::Moves;
        return if pullable {
            (vec![at(1), at(2)], vec![at(1), at(2)])
        } else {
            (vec![at(1)], vec![at(1), at(2)])
        };
    }
    let mut line = Vec::new();
    for k in 1..=(piston::PUSH_LIMIT as i32 + 1) {
        let p = at(k);
        line.push(p);
        if matches!(world.get_block(p), Block::Air) {
            return (line.clone(), line);
        }
        match piston::response_at(world, p, facing) {
            Response::Breaks => return (line.clone(), line),
            Response::Immovable => return (Vec::new(), line),
            Response::Moves | Response::PushOnly => {}
        }
    }
    // More than 12 blocks: the piston can never extend.
    (Vec::new(), line)
}

fn in_bounds(bounds: (BlockPos, BlockPos), p: BlockPos) -> bool {
    let lo = bounds.0.min(bounds.1);
    let hi = bounds.0.max(bounds.1);
    p.x >= lo.x && p.y >= lo.y && p.z >= lo.z && p.x <= hi.x && p.y <= hi.y && p.z <= hi.z
}

/// Finds the pistons in `bounds` and decides how redpiler runs each, or refuses the region.
pub fn analyze<W: World>(world: &W, bounds: (BlockPos, BlockPos)) -> Result<PistonPlan, Refusal> {
    let mut found = Vec::new();
    let mut moving = None;
    let mut heads = Vec::new();
    mchprs_world::for_each_block_optimized(world, bounds.0, bounds.1, |pos| {
        match world.get_block(pos) {
            Block::Piston { .. } | Block::StickyPiston { .. } => found.push(pos),
            Block::MovingPiston { .. } => moving = moving.or(Some(pos)),
            Block::PistonHead { facing, .. } => heads.push((pos, facing)),
            _ => {}
        }
    });
    if let Some(pos) = moving {
        return Err((pos, "a block moved by a piston"));
    }
    let mut plan = PistonPlan::default();
    if found.is_empty() && heads.is_empty() {
        return Ok(plan);
    }
    let state = world.redstone_state();
    let first = found
        .first()
        .or(heads.first().map(|(p, _)| p))
        .copied()
        .unwrap();
    let Some(state) = state else {
        return Err((first, "a piston in a world without engine state"));
    };
    if let Some(e) = state.block_events.first() {
        return Err((e.pos, "a piston in motion"));
    }
    if let Some(m) = state.moving_blocks.first() {
        return Err((m.pos, "a piston in motion"));
    }
    for &(head, facing) in &heads {
        let base = facing.opposite().offset_pos(head, 1);
        if !matches!(piston::piston_parts(world.get_block(base)), Some((_, true, f)) if f == facing)
        {
            return Err((head, "a piston head without its piston"));
        }
    }

    let mut lines: FxHashMap<BlockPos, Vec<BlockPos>> = FxHashMap::default();
    for &pos in &found {
        let (sticky, extended, facing) = piston::piston_parts(world.get_block(pos)).unwrap();
        let head = facing.offset_pos(pos, 1);
        if extended
            && !matches!(world.get_block(head), Block::PistonHead { facing: f, .. } if f == facing)
        {
            return Err((pos, "an extended piston without its head"));
        }
        let powered = piston::is_powered(world, pos, facing);
        if powered != extended && !(powered && !piston::can_extend(world, pos, facing)) {
            return Err((pos, "a piston waiting for a block update (BUD)"));
        }
        let (sweep, line) = line_of(world, pos, facing, sticky, extended);

        // Rule 2: nothing compiled in or next to the sweep.
        for &p in &sweep {
            for q in std::iter::once(p).chain(neighbors(p)) {
                if q == pos || (extended && q == head) {
                    continue;
                }
                if !in_bounds(bounds, q) {
                    return Err((q, "a piston that moves blocks at the edge of the region"));
                }
                if is_component(world.get_block(q)) {
                    return Err((q, "a redstone component next to a block a piston moves"));
                }
            }
            // A comparator two blocks away reads `p` through the block between.
            for face in BlockFace::values() {
                let c = p.offset(face).offset(face);
                if let Block::Comparator(comp) = world.get_block(c)
                    && comp.facing.block_face() == opposite(face)
                {
                    return Err((c, "a comparator reading a block a piston moves"));
                }
            }
        }
        // Rule 3: no observer watches the piston or its sweep.
        for &p in sweep.iter().chain(std::iter::once(&pos)) {
            for face in BlockFace::values() {
                let o = p.offset(face);
                if let Block::Observer { facing: of, .. } = world.get_block(o)
                    && of.offset_pos(o, 1) == p
                {
                    return Err((o, "an observer watching a piston or a block it moves"));
                }
            }
        }
        // Rule 1: no power around the block above (quasi-connectivity).
        let above = pos.offset(BlockFace::Top);
        for face in BlockFace::values() {
            if face == BlockFace::Bottom {
                continue;
            }
            let n = above.offset(face);
            if sweep.contains(&n) {
                continue;
            }
            let block = world.get_block(n);
            if can_power(block) {
                return Err((
                    n,
                    "power next to the block above a piston (quasi-connectivity)",
                ));
            }
            if block.is_solid()
                && let Some(m) = neighbors(n).find(|&m| can_power(world.get_block(m)))
            {
                return Err((
                    m,
                    "power next to the block above a piston (quasi-connectivity)",
                ));
            }
        }
        lines.insert(pos, line);
        plan.sites.push(PistonSite {
            pos,
            facing,
            sticky,
            tier: Tier::Actuator,
            sweep,
        });
    }

    // Pistons may not move pistons, and their lines may not overlap.
    let mut owner: FxHashMap<BlockPos, BlockPos> = FxHashMap::default();
    for site in &plan.sites {
        for &p in &lines[&site.pos] {
            if let Some(&other) = owner.get(&p)
                && other != site.pos
            {
                return Err((p, "two pistons that can move the same block"));
            }
            owner.insert(p, site.pos);
        }
    }
    let bases: FxHashSet<BlockPos> = plan.sites.iter().map(|s| s.pos).collect();
    for site in &plan.sites {
        if let Some(&p) = lines[&site.pos].iter().find(|p| bases.contains(p)) {
            return Err((p, "a piston that another piston can move"));
        }
    }
    Ok(plan)
}
