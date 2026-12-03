//! Pistons and sticky pistons in the interpreted engine.
//!
//! Written from the documented behaviour (see PARITY.md, section 5, for the sources):
//!
//! * **Power.** A piston is powered by any adjacent power source or powered block except the
//!   one in front of its face. Through quasi-connectivity it is also powered by anything that
//!   would power the block above it. The piston only looks at its power when it receives a
//!   block update, so it can be powered without noticing (a BUD).
//! * **Actions.** When an update finds that the piston should change, it queues an action. All
//!   queued actions run in the block-event phase of the game tick, after scheduled ticks.
//!   Before acting, the piston checks its power again.
//! * **Pushing.** It pushes the line of blocks in front of it, at most 12. Air ends the line.
//!   A fragile block (dust, torches, diodes, plants and so on) ends the line and is destroyed.
//!   An immovable block (obsidian, an extended piston, a block with a block entity, the world's
//!   height limits) stops the piston.
//! * **Travel.** Moved blocks and the head become `moving_piston` blocks at once, and land 2
//!   game ticks after the move starts, in the moving-block phase of the following game tick.
//! * **Retracting.** A sticky piston pulls the block in front of its head, unless that block
//!   is air, fragile, immovable or push-only.
//! * **Cut short.** If the piston loses power while the block it pushed is still moving, and
//!   either the move began in this game tick or scheduled ticks are running, the extension is
//!   cut short. The pushed block lands at once and a sticky piston leaves it behind ("block
//!   dropping", what 0-tick contraptions use).
//!
//! Not modelled: slime and honey blocks (not in MCHPRS's block list), item drops, entities.

use mchprs_blocks::blocks::{Block, PistonType};
use mchprs_blocks::{BlockFacing, BlockPos};
use mchprs_world::{BlockEvent, MovingBlock, PistonAction, TickPhase, World};

/// The most blocks one piston moves.
pub const PUSH_LIMIT: usize = 12;

/// How a block responds to being pushed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    Moves,
    /// Destroyed by the push; ends the line.
    Breaks,
    /// Stops the piston.
    Immovable,
    /// Can be pushed but not pulled.
    PushOnly,
}

/// (sticky, extended, facing) of a piston base.
pub fn piston_parts(block: Block) -> Option<(bool, bool, BlockFacing)> {
    match block {
        Block::Piston { extended, facing } => Some((false, extended, facing)),
        Block::StickyPiston { extended, facing } => Some((true, extended, facing)),
        _ => None,
    }
}

fn base(sticky: bool, extended: bool, facing: BlockFacing) -> Block {
    if sticky {
        Block::StickyPiston { extended, facing }
    } else {
        Block::Piston { extended, facing }
    }
}

fn head_type(sticky: bool) -> PistonType {
    if sticky {
        PistonType::Sticky
    } else {
        PistonType::Normal
    }
}

fn step(pos: BlockPos, dir: BlockFacing, n: i32) -> BlockPos {
    dir.offset_pos(pos, n)
}

/// The response of a block that is not a piston base.
pub fn response(block: Block) -> Response {
    let fragile = block.clone().get_pressure_plate_powered().is_some()
        || block.is_sign()
        || block.is_wall_sign()
        || block.can_place_block_in()
        || matches!(
            block,
            Block::RedstoneWire(_)
                | Block::RedstoneTorch { .. }
                | Block::RedstoneWallTorch { .. }
                | Block::Repeater(_)
                | Block::Comparator(_)
                | Block::Lever { .. }
                | Block::StoneButton { .. }
                | Block::TripwireHook { .. }
                | Block::Cake { .. }
                | Block::SeaPickle { .. }
        );
    if fragile {
        Response::Breaks
    } else if matches!(
        block,
        Block::Obsidian | Block::PistonHead { .. } | Block::MovingPiston { .. } | Block::EndPortalFrame { .. }
    ) || block.has_block_entity()
    {
        Response::Immovable
    } else {
        Response::Moves
    }
}

/// The response of the block at `pos` to a push or pull in direction `dir`, including the
/// world's height limits and piston bases (movable only when retracted).
pub fn response_at(world: &impl World, pos: BlockPos, dir: BlockFacing) -> Response {
    let Some(chunk) = world.get_chunk(pos.x.div_euclid(16), pos.z.div_euclid(16)) else {
        return Response::Immovable;
    };
    let top = chunk.sections.len() as i32 * 16 - 1;
    let block = world.get_block(pos);
    if pos.y < 0 || pos.y > top {
        return Response::Immovable;
    }
    if matches!(block, Block::Air) {
        return Response::Moves;
    }
    if (dir == BlockFacing::Down && pos.y == 0) || (dir == BlockFacing::Up && pos.y == top) {
        return Response::Immovable;
    }
    match piston_parts(block) {
        Some((_, true, _)) => Response::Immovable,
        Some((_, false, _)) => Response::Moves,
        None => response(block),
    }
}

/// What one piston action moves and destroys.
#[derive(Debug, Default)]
struct Plan {
    /// Positions of the blocks that move, nearest the piston first.
    moving: Vec<BlockPos>,
    destroyed: Vec<BlockPos>,
}

/// Plans a push (`pulling == false`: the line in front of the head) or a sticky pull (only
/// the block in front of the head, moving back into the head's place). `None`: the piston
/// is stuck (push) or pulls nothing (pull).
fn plan(world: &impl World, piston: BlockPos, facing: BlockFacing, pulling: bool) -> Option<Plan> {
    let mut plan = Plan::default();
    if pulling {
        let front = step(piston, facing, 2);
        if matches!(world.get_block(front), Block::Air) {
            return None;
        }
        return match response_at(world, front, facing.opposite()) {
            Response::Moves => {
                plan.moving.push(front);
                Some(plan)
            }
            _ => None,
        };
    }
    let mut pos = step(piston, facing, 1);
    loop {
        if matches!(world.get_block(pos), Block::Air) {
            return Some(plan);
        }
        match response_at(world, pos, facing) {
            Response::Immovable => return None,
            Response::Breaks => {
                plan.destroyed.push(pos);
                return Some(plan);
            }
            Response::Moves | Response::PushOnly => {
                if plan.moving.len() == PUSH_LIMIT {
                    return None;
                }
                plan.moving.push(pos);
            }
        }
        pos = step(pos, facing, 1);
    }
}

/// Whether a piston at rest at `pos` could extend now (its push is not blocked).
pub fn can_extend(world: &impl World, pos: BlockPos, facing: BlockFacing) -> bool {
    plan(world, pos, facing, false).is_some()
}

/// Whether the piston at `pos` is powered, quasi-connectivity included.
pub fn is_powered(world: &impl World, pos: BlockPos, facing: BlockFacing) -> bool {
    if let Some(powered) = world.piston_power(pos) {
        return powered;
    }
    let powers = |from: BlockPos, dir: BlockFacing| {
        crate::get_redstone_power(world.get_block(from), world, from, dir.block_face()) > 0
    };
    let above = step(pos, BlockFacing::Up, 1);
    BlockFacing::values().into_iter().any(|dir| {
        (dir != facing && powers(step(pos, dir, 1), dir))
            || (dir != BlockFacing::Down && powers(step(above, dir, 1), dir))
    })
}

fn state(world: &impl World) -> &mchprs_world::RedstoneState {
    world
        .redstone_state()
        .expect("pistons need a world with a RedstoneState (TestWorld, PlotWorld)")
}

fn state_mut(world: &mut impl World) -> &mut mchprs_world::RedstoneState {
    world
        .redstone_state_mut()
        .expect("pistons need a world with a RedstoneState (TestWorld, PlotWorld)")
}

fn moving(world: &impl World, pos: BlockPos) -> Option<MovingBlock> {
    state(world).moving_blocks.iter().find(|m| m.pos == pos).copied()
}

/// A piston received a block update.
pub fn on_neighbor_update(world: &mut impl World, pos: BlockPos) {
    let Some((_, extended, facing)) = piston_parts(world.get_block(pos)) else {
        return;
    };
    let powered = is_powered(world, pos, facing);
    let action = if powered && !extended {
        if plan(world, pos, facing, false).is_none() {
            return;
        }
        PistonAction::Extend
    } else if !powered && extended {
        let pushed = step(pos, facing, 2);
        let state = state(world);
        let now = state.game_tick();
        let early = matches!(world.get_block(pushed), Block::MovingPiston { facing: f, .. } if f == facing)
            && moving(world, pushed).is_some_and(|m| {
                m.extending
                    && (m.travelled == 0
                        || m.last_advanced == Some(now)
                        || state.phase == TickPhase::ScheduledTicks)
            });
        if early {
            PistonAction::RetractEarly
        } else {
            PistonAction::Retract
        }
    } else {
        return;
    };
    let events = &mut state_mut(world).block_events;
    let event = BlockEvent { pos, action };
    if !events.contains(&event) {
        events.push(event);
    }
}

/// The block-event phase: runs queued piston actions, and the ones they queue, until none
/// are left.
pub fn run_block_events(world: &mut impl World) {
    if world.redstone_state().is_none() {
        return;
    }
    while !state(world).block_events.is_empty() {
        let events = std::mem::take(&mut state_mut(world).block_events);
        for event in events {
            act(world, event.pos, event.action);
        }
    }
}

fn act(world: &mut impl World, pos: BlockPos, action: PistonAction) {
    let Some((sticky, _, facing)) = piston_parts(world.get_block(pos)) else {
        return;
    };
    let powered = is_powered(world, pos, facing);
    match action {
        PistonAction::Extend => {
            if !powered {
                return;
            }
            let Some(plan) = plan(world, pos, facing, false) else {
                return;
            };
            start_moves(world, pos, facing, sticky, true, plan);
            crate::set_block(world, pos, base(sticky, true, facing));
            crate::update_neighbors_at(world, pos);
        }
        PistonAction::Retract | PistonAction::RetractEarly if powered => {
            // Powered again before the action ran: stay extended.
            crate::set_block(world, pos, base(sticky, true, facing));
        }
        PistonAction::Retract | PistonAction::RetractEarly => retract(world, pos, facing, sticky, action),
    }
}

fn retract(world: &mut impl World, pos: BlockPos, facing: BlockFacing, sticky: bool, action: PistonAction) {
    let head = step(pos, facing, 1);
    if moving(world, head).is_some() {
        cut_short(world, head);
    }
    // The base itself travels back into place.
    world.set_block(pos, Block::MovingPiston { facing, ty: head_type(sticky) });
    add_moving(world, pos, base(sticky, false, facing), facing, false, true);
    crate::update_neighbors_at(world, pos);
    crate::observer::notify_observers(world, pos);

    if sticky {
        let front = step(pos, facing, 2);
        if moving(world, front).is_some_and(|m| m.extending && m.facing == facing)
            && matches!(world.get_block(front), Block::MovingPiston { .. })
        {
            // The block is still on its way out: it lands where it is (block dropping).
            cut_short(world, front);
            return;
        }
        if action == PistonAction::Retract
            && let Some(pull) = plan(world, pos, facing, true)
        {
            world.set_block(head, Block::Air);
            start_moves(world, pos, facing, sticky, false, pull);
            return;
        }
    }
    if crate::set_block(world, head, Block::Air) {
        crate::update_neighbors_at(world, head);
    }
}

fn add_moving(world: &mut impl World, pos: BlockPos, block: Block, facing: BlockFacing, extending: bool, is_piston_part: bool) {
    let blocks = &mut state_mut(world).moving_blocks;
    blocks.retain(|m| m.pos != pos);
    blocks.push(MovingBlock {
        pos,
        block: block.get_id(),
        facing,
        extending,
        is_piston_part,
        travelled: 0,
        last_advanced: None,
    });
}

/// Starts the moves of a plan: destroyed blocks vanish, every moving block (far end first)
/// becomes a `moving_piston` at its destination, and the head too when extending. The places
/// left empty turn to air. Neighbour updates follow, for the destroyed and vacated places and
/// then for the head.
fn start_moves(world: &mut impl World, piston: BlockPos, facing: BlockFacing, sticky: bool, extending: bool, plan: Plan) {
    let dir = if extending { facing } else { facing.opposite() };
    let head = step(piston, facing, 1);
    let blocks: Vec<Block> = plan.moving.iter().map(|&p| world.get_block(p)).collect();

    for &p in plan.destroyed.iter().rev() {
        world.set_block(p, Block::Air);
    }
    let mut filled = Vec::new();
    for (i, &from) in plan.moving.iter().enumerate().rev() {
        let to = step(from, dir, 1);
        crate::set_block(world, to, Block::MovingPiston { facing, ty: PistonType::Normal });
        add_moving(world, to, blocks[i], facing, extending, false);
        filled.push(to);
    }
    if extending {
        let ty = head_type(sticky);
        crate::set_block(world, head, Block::MovingPiston { facing, ty });
        add_moving(world, head, Block::PistonHead { ty, facing, short: false }, facing, true, true);
        filled.push(head);
    }
    let emptied: Vec<BlockPos> = plan.moving.iter().copied().filter(|p| !filled.contains(p)).collect();
    for &p in &emptied {
        world.set_block(p, Block::Air);
    }
    for &p in &emptied {
        crate::observer::notify_observers(world, p);
    }
    for &p in plan.destroyed.iter().rev().chain(plan.moving.iter().rev()) {
        crate::update_neighbors_at(world, p);
    }
    if extending {
        crate::update_neighbors_at(world, head);
    }
}

/// The moving-block phase: every block in motion travels one game tick; blocks that have
/// travelled 2 game ticks land.
pub fn advance_moving_blocks(world: &mut impl World) {
    let Some(state) = world.redstone_state() else {
        return;
    };
    let now = state.game_tick();
    let order: Vec<BlockPos> = state.moving_blocks.iter().map(|m| m.pos).collect();
    for pos in order {
        let blocks = &mut state_mut(world).moving_blocks;
        let Some(i) = blocks.iter().position(|m| m.pos == pos) else {
            continue;
        };
        if blocks[i].travelled < 2 {
            blocks[i].travelled += 1;
            blocks[i].last_advanced = Some(now);
            continue;
        }
        let m = blocks.remove(i);
        land(world, m, Block::from_id(m.block));
    }
}

/// Ends a move at once. The head of an extending piston vanishes; anything else lands.
fn cut_short(world: &mut impl World, pos: BlockPos) {
    let blocks = &mut state_mut(world).moving_blocks;
    let Some(i) = blocks.iter().position(|m| m.pos == pos) else {
        return;
    };
    let m = blocks.remove(i);
    let block = if m.is_piston_part && m.extending {
        Block::Air
    } else {
        Block::from_id(m.block)
    };
    land(world, m, block);
}

/// Places a block that stopped moving, updates its neighbours, then lets the block react to
/// its new surroundings (a moved observer fires, a moved piston checks its power).
fn land(world: &mut impl World, m: MovingBlock, block: Block) {
    if !matches!(world.get_block(m.pos), Block::MovingPiston { .. }) {
        return;
    }
    crate::set_block(world, m.pos, block);
    crate::update_neighbors_at(world, m.pos);
    if let Block::Observer { powered: false, .. } = block {
        crate::observer::schedule_pulse(world, m.pos);
    }
    let now = world.get_block(m.pos);
    crate::update(now, world, m.pos);
}
