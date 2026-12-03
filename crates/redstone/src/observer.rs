//! Observers (minecraft.wiki/w/Observer).
//!
//! An observer faces the block it watches (`facing`) and outputs from its back. When the
//! watched block changes state (a "shape update"), an unpowered observer schedules a
//! tick 1 rt later; the tick powers it for 1 rt (a second tick turns it off). While powered it
//! gives 15 weak and strong power out of its back only.
//!
//! In this engine block changes made through [`crate::set_block`] count as shape updates:
//! every state change the redstone engine and pistons make goes through it.

use mchprs_blocks::blocks::Block;
use mchprs_blocks::{BlockFace, BlockFacing, BlockPos};
use mchprs_world::{TickPriority, World};

/// Gives every observer that watches `pos` a shape update.
pub fn notify_observers(world: &mut impl World, pos: BlockPos) {
    for face in &crate::VANILLA_UPDATE_ORDER {
        let observer_pos = pos.offset(*face);
        if let Block::Observer {
            facing,
            powered: false,
        } = world.get_block(observer_pos)
        {
            // The observer at `pos + face` watches `pos` iff it faces back towards it.
            if facing.block_face() == opposite_face(*face) {
                schedule_pulse(world, observer_pos);
            }
        }
    }
}

/// Schedules the observer's pulse 1 rt from now, unless a tick is already pending.
pub fn schedule_pulse(world: &mut impl World, pos: BlockPos) {
    if !world.pending_tick_at(pos) {
        world.schedule_tick(pos, 1, TickPriority::Normal);
    }
}

/// The observer's scheduled tick: turn on (and schedule turning off 1 rt later), or turn off.
pub fn tick(world: &mut impl World, pos: BlockPos, facing: BlockFacing, powered: bool) {
    if powered {
        crate::set_block(
            world,
            pos,
            Block::Observer {
                facing,
                powered: false,
            },
        );
    } else {
        crate::set_block(
            world,
            pos,
            Block::Observer {
                facing,
                powered: true,
            },
        );
        world.schedule_tick(pos, 1, TickPriority::Normal);
    }
    update_output_side(world, pos, facing);
}

/// Updates the block behind the observer (where its output goes), then that block's
/// neighbours except the observer.
fn update_output_side(world: &mut impl World, pos: BlockPos, facing: BlockFacing) {
    let behind = facing.opposite().offset_pos(pos, 1);
    let block = world.get_block(behind);
    crate::update(block, world, behind);
    for face in &crate::VANILLA_UPDATE_ORDER {
        let neighbor = behind.offset(*face);
        if neighbor == pos {
            continue;
        }
        let block = world.get_block(neighbor);
        crate::update(block, world, neighbor);
    }
}

pub(crate) fn opposite_face(face: BlockFace) -> BlockFace {
    match face {
        BlockFace::Top => BlockFace::Bottom,
        BlockFace::Bottom => BlockFace::Top,
        BlockFace::North => BlockFace::South,
        BlockFace::South => BlockFace::North,
        BlockFace::East => BlockFace::West,
        BlockFace::West => BlockFace::East,
    }
}
