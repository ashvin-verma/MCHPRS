//! A very basic redstone implementation with focus on accuracy over speed.
//! This is the implementation that is used by default in low-performance
//! scenerio (i.e. regular buiding)

pub mod comparator;
pub mod noteblock;
pub mod observer;
pub mod piston;
pub mod race;
pub mod repeater;
pub mod wire;

use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::blocks::{Block, LeverFace, RedstoneWire};
use mchprs_blocks::{BlockDirection, BlockFace, BlockPos};
use mchprs_world::{TickPhase, TickPriority, World};

pub use mchprs_world::Parity;

/// Torch burnout window: 60 game ticks (minecraft.wiki/w/Redstone_Torch#Burnout).
pub const TORCH_TOGGLE_WINDOW_RT: u64 = 30;
/// The 8th turn-off inside the window burns the torch out.
pub const TORCH_MAX_TOGGLES: usize = 8;
/// 160 game ticks until a burnt-out torch checks again.
pub const TORCH_RESTART_DELAY_RT: u32 = 80;

/// Sets `block` at `pos` the way the engine changes blocks: if the block changed,
/// observers watching `pos` see the change (a "shape update"). Returns true if the
/// block changed. Code outside this crate that changes blocks (players, commands) may call
/// this to let observers see the change too.
pub fn set_block(world: &mut impl World, pos: BlockPos, block: Block) -> bool {
    let changed = world.set_block(pos, block);
    if changed {
        observer::notify_observers(world, pos);
    }
    changed
}

pub fn bool_to_ss(b: bool) -> u8 {
    match b {
        true => 15,
        false => 0,
    }
}

fn get_weak_power(
    block: Block,
    world: &impl World,
    pos: BlockPos,
    side: BlockFace,
    dust_power: bool,
) -> u8 {
    if block
        .clone()
        .get_pressure_plate_powered()
        .is_some_and(|powered| *powered)
    {
        return 15;
    }

    match block {
        Block::RedstoneTorch { lit: true } if side != BlockFace::Top => 15,
        Block::RedstoneWallTorch { lit: true, facing } if facing.block_face() != side => 15,
        Block::RedstoneBlock => 15,
        Block::Lever { powered, .. } if powered => 15,
        Block::StoneButton { powered, .. } if powered => 15,
        Block::Repeater(repeater) if repeater.facing.block_face() == side && repeater.powered => 15,
        Block::Observer {
            facing,
            powered: true,
        } if facing.block_face() == side => 15,
        Block::Comparator(comparator) if comparator.facing.block_face() == side => {
            if let Some(BlockEntity::Comparator { output_strength }) = world.get_block_entity(pos) {
                *output_strength
            } else {
                0
            }
        }
        Block::RedstoneWire(wire) if dust_power => match side {
            BlockFace::Top => wire.power,
            BlockFace::Bottom => 0,
            _ => {
                let direction = side.unwrap_direction();
                if wire::get_current_side(
                    wire::get_regulated_sides(wire, world, pos),
                    direction.opposite(),
                )
                .is_none()
                {
                    0
                } else {
                    wire.power
                }
            }
        },
        _ => 0,
    }
}

fn get_strong_power(
    block: Block,
    world: &impl World,
    pos: BlockPos,
    side: BlockFace,
    dust_power: bool,
) -> u8 {
    if block
        .clone()
        .get_pressure_plate_powered()
        .is_some_and(|powered| *powered)
        && side == BlockFace::Top
    {
        return 15;
    }

    match block {
        Block::RedstoneTorch { lit: true } if side == BlockFace::Bottom => 15,
        Block::RedstoneWallTorch { lit: true, .. } if side == BlockFace::Bottom => 15,
        Block::Lever {
            face,
            facing,
            powered,
        } => bool_to_ss(
            match side {
                BlockFace::Top => face == LeverFace::Floor,
                BlockFace::Bottom => face == LeverFace::Ceiling,
                _ => face == LeverFace::Wall && facing == side.unwrap_direction(),
            } && powered,
        ),
        Block::StoneButton {
            face,
            facing,
            powered,
        } => bool_to_ss(
            match side {
                BlockFace::Top => face == LeverFace::Floor,
                BlockFace::Bottom => face == LeverFace::Ceiling,
                _ => face == LeverFace::Wall && facing == side.unwrap_direction(),
            } && powered,
        ),
        Block::RedstoneWire { .. } => get_weak_power(block, world, pos, side, dust_power),
        Block::Repeater(_) => get_weak_power(block, world, pos, side, dust_power),
        Block::Comparator(_) => get_weak_power(block, world, pos, side, dust_power),
        Block::Observer { .. } => get_weak_power(block, world, pos, side, dust_power),
        _ => 0,
    }
}

fn get_max_strong_power(world: &impl World, pos: BlockPos, dust_power: bool) -> u8 {
    let mut max_power = 0;
    for side in &BlockFace::values() {
        let block = world.get_block(pos.offset(*side));
        max_power = max_power.max(get_strong_power(
            block,
            world,
            pos.offset(*side),
            *side,
            dust_power,
        ));
    }
    max_power
}

pub fn get_redstone_power(
    block: Block,
    world: &impl World,
    pos: BlockPos,
    facing: BlockFace,
) -> u8 {
    if block.is_solid() {
        get_max_strong_power(world, pos, true)
    } else {
        get_weak_power(block, world, pos, facing, true)
    }
}

fn get_redstone_power_no_dust(
    block: Block,
    world: &impl World,
    pos: BlockPos,
    facing: BlockFace,
) -> u8 {
    if block.is_solid() {
        get_max_strong_power(world, pos, false)
    } else {
        get_weak_power(block, world, pos, facing, false)
    }
}

pub fn torch_should_be_off(world: &impl World, pos: BlockPos) -> bool {
    let bottom_pos = pos.offset(BlockFace::Bottom);
    let bottom_block = world.get_block(bottom_pos);
    get_redstone_power(bottom_block, world, bottom_pos, BlockFace::Top) > 0
}

pub fn wall_torch_should_be_off(
    world: &impl World,
    pos: BlockPos,
    direction: BlockDirection,
) -> bool {
    let wall_pos = pos.offset(direction.opposite().block_face());
    let wall_block = world.get_block(wall_pos);
    get_redstone_power(
        wall_block,
        world,
        wall_pos,
        direction.opposite().block_face(),
    ) > 0
}

pub fn redstone_lamp_should_be_lit(world: &impl World, pos: BlockPos) -> bool {
    for face in &BlockFace::values() {
        let neighbor_pos = pos.offset(*face);
        if get_redstone_power(world.get_block(neighbor_pos), world, neighbor_pos, *face) > 0 {
            return true;
        }
    }
    false
}

fn diode_get_input_strength(world: &impl World, pos: BlockPos, facing: BlockDirection) -> u8 {
    let input_pos = pos.offset(facing.block_face());
    let input_block = world.get_block(input_pos);
    let mut power = get_redstone_power(input_block, world, input_pos, facing.block_face());
    if power == 0
        && let Block::RedstoneWire(wire) = input_block
    {
        power = wire.power;
    }
    power
}

pub fn update(block: Block, world: &mut impl World, pos: BlockPos) {
    if world.handles_update(pos) {
        return;
    }
    match block {
        Block::RedstoneWire(wire) => {
            wire::on_neighbor_updated(wire, world, pos);
        }
        Block::RedstoneTorch { lit } => {
            if lit == torch_should_be_off(world, pos) && !world.pending_tick_at(pos) {
                world.schedule_tick(pos, 1, TickPriority::Normal);
            }
        }
        Block::RedstoneWallTorch { lit, facing } => {
            if lit == wall_torch_should_be_off(world, pos, facing) && !world.pending_tick_at(pos) {
                world.schedule_tick(pos, 1, TickPriority::Normal);
            }
        }
        Block::Repeater(repeater) => {
            repeater::on_neighbor_updated(repeater, world, pos);
        }
        Block::Comparator(comparator) => {
            comparator::update(comparator, world, pos);
        }
        Block::Piston { .. } | Block::StickyPiston { .. } => {
            piston::on_neighbor_update(world, pos);
        }
        Block::RedstoneLamp { lit } => {
            let should_be_lit = redstone_lamp_should_be_lit(world, pos);
            if lit && !should_be_lit {
                world.schedule_tick(pos, 2, TickPriority::Normal);
            } else if !lit && should_be_lit {
                crate::set_block(world, pos, Block::RedstoneLamp { lit: true });
            }
        }
        Block::IronTrapdoor {
            powered,
            facing,
            half,
            waterlogged,
            ..
        } => {
            let should_be_powered = redstone_lamp_should_be_lit(world, pos);
            if powered != should_be_powered {
                let new_block = Block::IronTrapdoor {
                    facing,
                    half,
                    powered: should_be_powered,
                    open: should_be_powered,
                    waterlogged,
                };
                crate::set_block(world, pos, new_block);
            }
        }
        Block::NoteBlock {
            instrument: _instrument,
            note,
            ..
        } => {
            let should_be_powered = redstone_lamp_should_be_lit(world, pos);
            // We need to recheck if the live version of the block is powered,
            // because the supplied block is cached and could be outdated
            let Block::NoteBlock { powered, .. } = world.get_block(pos) else {
                unreachable!("Underlying block changed, this should never happen")
            };
            if powered != should_be_powered {
                // Hack: Update the instrument only just before the noteblock is updated
                let instrument = noteblock::get_noteblock_instrument(world, pos);
                let new_block = Block::NoteBlock {
                    instrument,
                    note,
                    powered: should_be_powered,
                };

                if should_be_powered && noteblock::is_noteblock_unblocked(world, pos) {
                    noteblock::play_note(world, pos, instrument, note);
                }
                crate::set_block(world, pos, new_block);
            }
        }
        _ => {}
    }
}

pub fn tick(block: Block, world: &mut impl World, pos: BlockPos) {
    match block {
        Block::Repeater(repeater) => {
            repeater::tick(repeater, world, pos);
        }
        Block::Comparator(comparator) => {
            comparator::tick(comparator, world, pos);
        }
        Block::RedstoneTorch { lit } => {
            let should_be_off = torch_should_be_off(world, pos);
            torch_tick(world, pos, lit, should_be_off, |lit| Block::RedstoneTorch {
                lit,
            });
        }
        Block::RedstoneWallTorch { lit, facing } => {
            let should_be_off = wall_torch_should_be_off(world, pos, facing);
            torch_tick(world, pos, lit, should_be_off, |lit| {
                Block::RedstoneWallTorch { lit, facing }
            });
        }
        Block::Observer { facing, powered } => {
            observer::tick(world, pos, facing, powered);
        }
        Block::RedstoneLamp { lit } => {
            let should_be_lit = redstone_lamp_should_be_lit(world, pos);
            if lit && !should_be_lit {
                crate::set_block(world, pos, Block::RedstoneLamp { lit: false });
            }
        }
        Block::StoneButton {
            powered,
            face,
            facing,
        } => {
            if powered {
                crate::set_block(world, 
                    pos,
                    Block::StoneButton {
                        face,
                        facing,
                        powered: false,
                    },
                );
                update_surrounding_blocks(world, pos);
                match face {
                    LeverFace::Ceiling => {
                        update_surrounding_blocks(world, pos.offset(BlockFace::Top));
                    }
                    LeverFace::Floor => {
                        update_surrounding_blocks(world, pos.offset(BlockFace::Bottom));
                    }
                    LeverFace::Wall => {
                        update_surrounding_blocks(world, pos.offset(facing.opposite().block_face()))
                    }
                }
            }
        }
        _ => {}
    }
}

fn torch_tick(
    world: &mut impl World,
    pos: BlockPos,
    lit: bool,
    should_be_off: bool,
    make: impl Fn(bool) -> Block,
) {
    if !world.parity().torch_burnout {
        if lit && should_be_off {
            crate::set_block(world, pos, make(false));
            update_surrounding_blocks(world, pos);
        } else if !lit && !should_be_off {
            crate::set_block(world, pos, make(true));
            update_surrounding_blocks(world, pos);
        }
        return;
    }

    // Torch tick with burnout.
    let now = torch_clock(world);
    let toggles = &mut world.redstone_state_mut().unwrap().torch_toggles;
    let stale = toggles
        .iter()
        .take_while(|&&(_, t)| now - t > TORCH_TOGGLE_WINDOW_RT)
        .count();
    toggles.drain(..stale);
    if lit {
        if should_be_off {
            crate::set_block(world, pos, make(false));
            update_surrounding_blocks(world, pos);
            if torch_toggled_too_often(world, pos, now, true) {
                world.schedule_tick(pos, TORCH_RESTART_DELAY_RT, TickPriority::Normal);
            }
        }
    } else if !should_be_off && !torch_toggled_too_often(world, pos, now, false) {
        crate::set_block(world, pos, make(true));
        update_surrounding_blocks(world, pos);
    }
}

fn torch_clock(world: &impl World) -> u64 {
    world
        .redstone_state()
        .and_then(|s| s.clock)
        .expect("torch burnout (Parity::torch_burnout) needs the world clock: run the world's ticks with mchprs_redstone::tick_world")
}

/// Whether the torch at `pos` has turned off too often within the burnout window.
fn torch_toggled_too_often(world: &mut impl World, pos: BlockPos, now: u64, log: bool) -> bool {
    let toggles = &mut world.redstone_state_mut().unwrap().torch_toggles;
    if log {
        toggles.push((pos, now));
    }
    toggles.iter().filter(|(p, _)| *p == pos).count() >= TORCH_MAX_TOGGLES
}

/// Runs one redstone tick of the interpreted engine: two game ticks, an even one and an odd
/// one. Each game tick has three phases, in the order the wiki's game-tick description gives
/// (minecraft.wiki/w/Tick):
/// 1. scheduled ticks that are due (by time, then priority, then scheduling order);
/// 2. block events (piston actions), including those they queue;
/// 3. blocks in motion travel, and the ones that have arrived land.
///
/// Redstone components only ever schedule whole redstone ticks, so without pistons the odd
/// game tick has nothing to do and the even one is exactly the classic MCHPRS tick loop:
/// sort the pending ticks by delay and priority, count them down, and run the ones that are
/// due. Pistons can create odd-phase work: blocks land in the moving-block phase, and piston
/// actions they cause run in the next game tick. Ticks scheduled during an odd game tick are
/// due on an odd game tick. Worlds with parity features or pistons must use this function.
pub fn tick_world(world: &mut impl World) {
    if let Some(state) = world.redstone_state_mut() {
        state.clock = Some(state.clock.map_or(1, |c| c + 1));
    }
    for odd in [false, true] {
        set_phase(world, odd, TickPhase::ScheduledTicks);
        let pending_before = world.tick_entries_mut().map_or(0, |t| t.len());
        let ran = run_due_ticks(world, odd);
        set_phase(world, odd, TickPhase::BlockEvents);
        piston::run_block_events(world);
        set_phase(world, odd, TickPhase::MovingBlocks);
        piston::advance_moving_blocks(world);
        set_phase(world, false, TickPhase::Idle);
        if odd {
            // Ticks scheduled during the odd game tick fall on odd game ticks.
            let new: Vec<BlockPos> = match world.tick_entries_mut() {
                Some(t) => t[pending_before - ran..].iter().map(|e| e.pos).collect(),
                None => Vec::new(),
            };
            if let Some(state) = world.redstone_state_mut() {
                state.odd_ticks.extend(new);
            }
        }
    }
}

fn set_phase(world: &mut impl World, odd: bool, phase: TickPhase) {
    if let Some(state) = world.redstone_state_mut() {
        state.odd_half = odd;
        state.phase = phase;
    }
}

/// Runs the scheduled ticks due in this half of the redstone tick and returns how many ran.
/// The even half first counts every pending tick down by one redstone tick.
fn run_due_ticks(world: &mut impl World, odd: bool) -> usize {
    if !odd {
        let ticks = world
            .tick_entries_mut()
            .expect("tick_world needs a world that exposes its tick list");
        ticks.sort_by_key(|e| (e.ticks_left, e.tick_priority));
        for pending in ticks.iter_mut() {
            pending.ticks_left = pending.ticks_left.saturating_sub(1);
        }
    }
    let mut ran = 0;
    loop {
        let odd_ticks: Vec<BlockPos> = world
            .redstone_state()
            .map_or(Vec::new(), |s| s.odd_ticks.clone());
        let ticks = world.tick_entries_mut().unwrap();
        // Due ticks are at the front (sorted, and new ticks are never due at once). Without
        // odd-phase ticks this is the classic loop: run the first due tick in the even half.
        let next = ticks
            .iter()
            .take_while(|e| e.ticks_left == 0)
            .position(|e| odd_ticks.contains(&e.pos) == odd);
        let Some(i) = next else { break };
        if world.redstone_state().is_some_and(|s| s.check_races) {
            let ticks = world.tick_entries_mut().unwrap();
            let priority = ticks[i].tick_priority;
            let group: Vec<_> = ticks
                .iter()
                .skip(i)
                .take_while(|e| e.ticks_left == 0 && e.tick_priority == priority)
                .filter(|e| odd_ticks.contains(&e.pos) == odd)
                .cloned()
                .collect();
            if group.len() > 1 {
                ran += group.len();
                race::run_group(world, group);
                continue;
            }
        }
        let ticks = world.tick_entries_mut().unwrap();
        let entry = ticks.remove(i);
        if odd && let Some(state) = world.redstone_state_mut() {
            state.odd_ticks.retain(|p| *p != entry.pos);
        }
        ran += 1;
        tick(world.get_block(entry.pos), world, entry.pos);
    }
    ran
}

/// The order of a block update to all six neighbours: west, east, down, up, north, south
/// (minecraft.wiki/w/Block_update).
pub const VANILLA_UPDATE_ORDER: [BlockFace; 6] = [
    BlockFace::West,
    BlockFace::East,
    BlockFace::Bottom,
    BlockFace::Top,
    BlockFace::North,
    BlockFace::South,
];

/// A block update for the six blocks around `pos`, in [`VANILLA_UPDATE_ORDER`].
pub fn update_neighbors_at(world: &mut impl World, pos: BlockPos) {
    for face in &VANILLA_UPDATE_ORDER {
        let neighbor_pos = pos.offset(*face);
        let block = world.get_block(neighbor_pos);
        update(block, world, neighbor_pos);
    }
}

pub fn update_wire_neighbors(world: &mut impl World, pos: BlockPos) {
    for direction in &BlockFace::values() {
        let neighbor_pos = pos.offset(*direction);
        let block = world.get_block(neighbor_pos);
        update(block, world, neighbor_pos);
        for n_direction in &BlockFace::values() {
            let n_neighbor_pos = neighbor_pos.offset(*n_direction);
            let block = world.get_block(n_neighbor_pos);
            update(block, world, n_neighbor_pos);
        }
    }
}

pub fn update_surrounding_blocks(world: &mut impl World, pos: BlockPos) {
    for direction in &BlockFace::values() {
        let neighbor_pos = pos.offset(*direction);
        let block = world.get_block(neighbor_pos);
        update(block, world, neighbor_pos);

        // Also update diagonal blocks

        let up_pos = neighbor_pos.offset(BlockFace::Top);
        let up_block = world.get_block(up_pos);
        update(up_block, world, up_pos);

        let down_pos = neighbor_pos.offset(BlockFace::Bottom);
        let down_block = world.get_block(down_pos);
        update(down_block, world, down_pos);
    }
}

pub fn is_diode(block: Block) -> bool {
    matches!(block, Block::Repeater(_) | Block::Comparator(_))
}

/// Returns true if the action was handled
pub fn on_use(block: Block, world: &mut impl World, pos: BlockPos) -> bool {
    match block {
        Block::Repeater(mut repeater) => {
            repeater.delay += 1;
            if repeater.delay > 4 {
                repeater.delay -= 4;
            }
            crate::set_block(world, pos, Block::Repeater(repeater));
            true
        }
        Block::Comparator(comparator) => {
            let mut comparator = comparator;
            comparator.mode = comparator.mode.toggle();
            comparator::tick(comparator, world, pos);
            crate::set_block(world, pos, Block::Comparator(comparator));
            true
        }
        Block::Lever {
            face,
            facing,
            powered,
        } => {
            crate::set_block(world, 
                pos,
                Block::Lever {
                    powered: !powered,
                    face,
                    facing,
                },
            );
            update_surrounding_blocks(world, pos);
            match face {
                LeverFace::Ceiling => {
                    update_surrounding_blocks(world, pos.offset(BlockFace::Top));
                }
                LeverFace::Floor => {
                    update_surrounding_blocks(world, pos.offset(BlockFace::Bottom));
                }
                LeverFace::Wall => {
                    update_surrounding_blocks(world, pos.offset(facing.opposite().block_face()))
                }
            }
            true
        }
        Block::StoneButton {
            powered,
            face,
            facing,
        } => {
            if !powered {
                crate::set_block(world, 
                    pos,
                    Block::StoneButton {
                        powered: true,
                        face,
                        facing,
                    },
                );
                world.schedule_tick(pos, 10, TickPriority::Normal);
                update_surrounding_blocks(world, pos);
                match face {
                    LeverFace::Ceiling => {
                        update_surrounding_blocks(world, pos.offset(BlockFace::Top));
                    }
                    LeverFace::Floor => {
                        update_surrounding_blocks(world, pos.offset(BlockFace::Bottom));
                    }
                    LeverFace::Wall => {
                        update_surrounding_blocks(world, pos.offset(facing.opposite().block_face()))
                    }
                }
            }
            true
        }
        Block::RedstoneWire(wire) => {
            if wire::is_dot(wire) || wire::is_cross(wire) {
                let mut new_wire = if wire::is_cross(wire) {
                    RedstoneWire::default()
                } else {
                    wire::make_cross(0)
                };
                new_wire.power = wire.power;
                new_wire = wire::get_regulated_sides(new_wire, world, pos);
                if wire != new_wire {
                    crate::set_block(world, pos, Block::RedstoneWire(new_wire));
                    update_wire_neighbors(world, pos);
                    return true;
                }
            }
            false
        }
        Block::NoteBlock { note, powered, .. } => {
            let note = (note + 1) % 25;
            let instrument = noteblock::get_noteblock_instrument(world, pos);

            crate::set_block(world, 
                pos,
                Block::NoteBlock {
                    instrument,
                    note,
                    powered,
                },
            );

            if noteblock::is_noteblock_unblocked(world, pos) {
                noteblock::play_note(world, pos, instrument, note);
            }

            true
        }
        _ => false,
    }
}
