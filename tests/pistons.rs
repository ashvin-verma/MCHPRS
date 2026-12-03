//! Pistons on redpiler (PARITY.md, section 5). Every world runs side by side on the
//! interpreted engine and on redpiler, and every block must match after every redstone tick.

mod common;
use common::*;

use mchprs_blocks::blocks::{Block, LeverFace};
use mchprs_blocks::{BlockDirection, BlockFacing, BlockPos};
use mchprs_redpiler::BackendVariant;
use mchprs_world::{testing::TestWorld, World};

fn world() -> TestWorld {
    TestWorld::new(2, 1, 2)
}

fn piston(sticky: bool, facing: BlockFacing) -> Block {
    if sticky {
        Block::StickyPiston {
            extended: false,
            facing,
        }
    } else {
        Block::Piston {
            extended: false,
            facing,
        }
    }
}

fn lever_wall(world: &mut TestWorld, pos: BlockPos, facing: BlockDirection) {
    world.set_block(
        pos,
        Block::Lever {
            face: LeverFace::Wall,
            facing,
            powered: false,
        },
    );
}

fn bounds(w: &TestWorld) -> (BlockPos, BlockPos) {
    (
        pos(0, 0, 0),
        pos(w.x_size * 16 - 1, w.y_size * 16 - 1, w.z_size * 16 - 1),
    )
}

/// Lever flips at these ticks: on, off, on, ... with 1 rt pulses, same-tick double flips and
/// long holds.
fn flips(at: BlockPos) -> Vec<(usize, BlockPos)> {
    [0, 4, 5, 6, 7, 8, 8, 12, 13, 20, 20, 21, 30, 32, 33, 34, 40]
        .into_iter()
        .map(|t| (t, at))
        .collect()
}

fn check(w: TestWorld, inputs: &[(usize, BlockPos)], ticks: usize, backend: TestBackend) {
    assert_eq!(mchprs_redpiler::check_supported(&w, bounds(&w)), Ok(()));
    let changes = assert_same_as_interpreted(&w, backend, ticks, inputs);
    assert!(changes > 0, "nothing happened");
}

// ---------------------------------------------------------------------------------------
// Actuators: pistons whose moves cannot affect the compiled graph.

/// Piston at (2,1,2) facing east, wall lever at (1,1,2) on the sandstone at (0,1,2), two
/// stone blocks in front and a lamp the lever lights.
fn lever_piston(sticky: bool) -> TestWorld {
    let mut w = world();
    w.set_block(pos(2, 1, 2), piston(sticky, BlockFacing::East));
    w.set_block(pos(0, 1, 2), Block::Sandstone {});
    lever_wall(&mut w, pos(1, 1, 2), BlockDirection::East);
    w.set_block(pos(3, 1, 2), Block::Stone {});
    w.set_block(pos(4, 1, 2), Block::Stone {});
    w.set_block(pos(1, 1, 3), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(actuator_lever_piston);
fn actuator_lever_piston(backend: TestBackend) {
    for sticky in [false, true] {
        check(lever_piston(sticky), &flips(pos(1, 1, 2)), 50, backend);
    }
}

/// Lever (1,1,2) -> repeater (2,1,2) of the given delay -> piston (3,1,2) facing east, stone
/// at (4,1,2). The repeater's scheduled tick moves the piston in the same game tick.
fn repeater_piston(sticky: bool, delay: u8) -> TestWorld {
    let mut w = world();
    w.set_block(pos(3, 1, 2), piston(sticky, BlockFacing::East));
    w.set_block(pos(4, 1, 2), Block::Stone {});
    make_lever(&mut w, pos(1, 1, 2));
    make_repeater(&mut w, pos(2, 1, 2), delay, BlockDirection::West);
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(actuator_repeater_piston);
fn actuator_repeater_piston(backend: TestBackend) {
    for sticky in [false, true] {
        for delay in [1, 2, 4] {
            check(
                repeater_piston(sticky, delay),
                &flips(pos(1, 1, 2)),
                50,
                backend,
            );
        }
    }
}

/// Lever (0,1,2) -> dust (1,1,2) watched by an observer at (1,1,3) facing north, whose back
/// powers the sticky piston at (1,1,4) facing south, with stone in front at (1,1,5). Each
/// 1 rt observer pulse cuts the extension short: the piston leaves its block behind.
fn observer_piston() -> TestWorld {
    let mut w = world();
    make_lever(&mut w, pos(0, 1, 2));
    make_wire(&mut w, pos(1, 1, 2));
    w.set_block(
        pos(1, 1, 3),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    w.set_block(pos(1, 1, 4), piston(true, BlockFacing::South));
    w.set_block(pos(1, 1, 5), Block::Stone {});
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(actuator_observer_pulse_drops_block);
fn actuator_observer_pulse_drops_block(backend: TestBackend) {
    check(observer_piston(), &flips(pos(0, 1, 2)), 50, backend);
}

/// A torch on the sandstone at (1,1,2) (switched by the wall lever at (0,1,2)) powers the
/// piston at (2,2,2) facing east, which starts extended.
fn torch_piston(sticky: bool) -> TestWorld {
    let mut w = world();
    w.set_block(pos(1, 1, 2), Block::Sandstone {});
    lever_wall(&mut w, pos(0, 1, 2), BlockDirection::West);
    w.set_block(pos(1, 2, 2), Block::RedstoneTorch { lit: true });
    w.set_block(pos(2, 2, 2), piston(sticky, BlockFacing::East));
    w.set_block(pos(3, 2, 2), Block::Stone {});
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(actuator_torch_piston);
fn actuator_torch_piston(backend: TestBackend) {
    for sticky in [false, true] {
        let w = torch_piston(sticky);
        assert!(matches!(
            w.get_block(pos(2, 2, 2)),
            Block::Piston { extended: true, .. } | Block::StickyPiston { extended: true, .. }
        ));
        check(w, &flips(pos(0, 1, 2)), 50, backend);
    }
}

/// A pulse circulating in a ring of three repeaters (delay 1) powers a sticky piston at
/// (9,1,5) facing east through the dust branch (8,1,5): a clock.
fn ring_clock_piston() -> TestWorld {
    let mut w = world();
    make_repeater(&mut w, pos(5, 1, 5), 1, BlockDirection::West);
    make_wire(&mut w, pos(6, 1, 5));
    make_wire(&mut w, pos(7, 1, 5));
    make_repeater(&mut w, pos(7, 1, 6), 1, BlockDirection::North);
    make_wire(&mut w, pos(7, 1, 7));
    make_wire(&mut w, pos(6, 1, 7));
    make_repeater(&mut w, pos(5, 1, 7), 1, BlockDirection::East);
    make_wire(&mut w, pos(4, 1, 7));
    make_wire(&mut w, pos(4, 1, 6));
    make_wire(&mut w, pos(4, 1, 5));
    make_lever(&mut w, pos(3, 1, 5));
    make_wire(&mut w, pos(8, 1, 5));
    w.set_block(pos(9, 1, 5), piston(true, BlockFacing::East));
    w.set_block(pos(10, 1, 5), Block::Stone {});
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(actuator_ring_clock);
fn actuator_ring_clock(backend: TestBackend) {
    let lever = pos(3, 1, 5);
    check(
        ring_clock_piston(),
        &[(0, lever), (1, lever), (9, lever), (11, lever)],
        80,
        backend,
    );
}

test_all_backends_opt!(actuator_push_limit);
fn actuator_push_limit(backend: TestBackend) {
    for n in [12, 13] {
        let mut w = world();
        w.set_block(pos(2, 1, 2), piston(true, BlockFacing::East));
        w.set_block(pos(0, 1, 2), Block::Sandstone {});
        lever_wall(&mut w, pos(1, 1, 2), BlockDirection::East);
        for i in 0..n {
            w.set_block(pos(3 + i, 1, 2), Block::Stone {});
        }
        settle(&mut w, 100);
        let inputs = flips(pos(1, 1, 2));
        if n == 12 {
            check(w, &inputs, 50, backend);
        } else {
            assert_eq!(mchprs_redpiler::check_supported(&w, bounds(&w)), Ok(()));
            assert_same_as_interpreted(&w, backend, 50, &inputs);
        }
    }
}

/// Stopping redpiler hands the pistons' actions and moves under way back to the world: the
/// interpreted engine carries on exactly where redpiler stopped.
fn check_reset(w: &TestWorld, inputs: &[(usize, BlockPos)], ticks: usize, backend: TestBackend) {
    for cut in 0..ticks {
        let mut reference = BackendRunner::new(w.clone(), TestBackend::Redstone);
        let mut subject = BackendRunner::new(w.clone(), backend);
        for t in 0..ticks {
            if t == cut {
                subject.reset_to_interpreted();
            }
            for &(at, pos) in inputs {
                if at == t {
                    reference.use_block(pos);
                    subject.use_block(pos);
                }
            }
            reference.tick();
            subject.tick();
            assert_eq!(
                snapshot(reference.world(), false),
                snapshot(subject.world(), false),
                "cut at {cut}, tick {}",
                t + 1
            );
        }
    }
}

#[test]
fn reset_mid_move() {
    let backend = TestBackend::Redpiler(BackendVariant::Direct);
    check_reset(&observer_piston(), &flips(pos(0, 1, 2)), 40, backend);
    check_reset(&repeater_piston(true, 1), &flips(pos(1, 1, 2)), 40, backend);
    check_reset(&lever_piston(true), &flips(pos(1, 1, 2)), 40, backend);
}

// ---------------------------------------------------------------------------------------
// Dynamic pistons: moves that change the graph.

fn dynamic(w: &TestWorld) -> bool {
    mchprs_redpiler::pistons::analyze(w, bounds(w))
        .expect("refused")
        .dynamic
}

fn check_dynamic(w: TestWorld, inputs: &[(usize, BlockPos)], ticks: usize, backend: TestBackend) {
    assert!(dynamic(&w), "not a dynamic world");
    check(w, inputs, ticks, backend);
}

fn wall_lever(w: &mut TestWorld, lever: BlockPos, support: BlockPos, facing: BlockDirection) {
    w.set_block(support, Block::Sandstone {});
    lever_wall(w, lever, facing);
}

/// Sticky piston (2,1,2) facing east (lever at (1,1,2)) pushes the redstone block at (3,1,2)
/// to (4,1,2): it powers the dust (4,1,3), (4,1,4) to the lamp (4,1,5), the repeater
/// (5,1,2) (input west) and the lamp (6,1,2) behind it. Pulled back, it powers the lamp at
/// (3,1,1).
fn push_redstone_block() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    w.set_block(pos(4, 1, 2), Block::Air {});
    make_wire(&mut w, pos(4, 1, 3));
    make_wire(&mut w, pos(4, 1, 4));
    w.set_block(pos(4, 1, 5), Block::RedstoneLamp { lit: false });
    make_repeater(&mut w, pos(5, 1, 2), 1, BlockDirection::West);
    w.set_block(pos(6, 1, 2), Block::RedstoneLamp { lit: false });
    w.set_block(pos(3, 1, 1), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_push_redstone_block);
fn dynamic_push_redstone_block(backend: TestBackend) {
    check_dynamic(push_redstone_block(), &flips(pos(1, 1, 2)), 50, backend);
}

/// The piston (2,1,2) pushes stone into powered dust: (3,1,2) stone, dust (4,1,2) to (6,1,2)
/// powered by the lever (4,1,1), lamp (7,1,2). The push destroys the dust at (4,1,2); the
/// stone lands there and the dust beyond loses its power. Also a pushed solid block that
/// conducts: a repeater (3,1,3) (input south, from the lever (3,1,4)) powers the stone.
fn push_into_dust(sticky: bool) -> TestWorld {
    let mut w = lever_piston(sticky);
    w.set_block(pos(4, 1, 2), Block::Air {});
    make_lever(&mut w, pos(4, 1, 1));
    for x in 4..=6 {
        make_wire(&mut w, pos(x, 1, 2));
    }
    w.set_block(pos(7, 1, 2), Block::RedstoneLamp { lit: false });
    make_repeater(&mut w, pos(3, 1, 3), 1, BlockDirection::South);
    make_lever(&mut w, pos(3, 1, 4));
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_push_into_dust);
fn dynamic_push_into_dust(backend: TestBackend) {
    for sticky in [false, true] {
        let mut inputs = vec![(1, pos(4, 1, 1)), (15, pos(3, 1, 4)), (36, pos(3, 1, 4))];
        inputs.extend(flips(pos(1, 1, 2)));
        check_dynamic(push_into_dust(sticky), &inputs, 50, backend);
    }
}

/// The sticky piston (2,1,2) pushes and pulls the stone (3,1,2) to (4,1,2), under the torch
/// (4,2,2) (which stays when the stone leaves: MCHPRS keeps unsupported blocks). The
/// repeater (4,1,3) (input south, from the lever (4,1,4)) powers the stone's new place: the
/// stone there turns the torch off. A lamp beside the torch.
fn move_components() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(pos(4, 1, 2), Block::Air {});
    w.set_block(pos(4, 2, 2), Block::RedstoneTorch { lit: true });
    w.set_block(pos(5, 2, 2), Block::RedstoneLamp { lit: false });
    make_repeater(&mut w, pos(4, 1, 3), 1, BlockDirection::South);
    make_lever(&mut w, pos(4, 1, 4));
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_move_components);
fn dynamic_move_components(backend: TestBackend) {
    let mut inputs = flips(pos(1, 1, 2));
    inputs.extend([(2, pos(4, 1, 4)), (25, pos(4, 1, 4)), (31, pos(4, 1, 4))]);
    check_dynamic(move_components(), &inputs, 50, backend);
}

/// A block-moving memory cell. The sticky piston (2,1,2) faces east; the redstone block
/// (3,1,2), once pushed to (4,1,2), lights the lamp (5,1,2) and powers the dust (4,1,3),
/// (4,1,4), (3,1,4), (2,1,4) into a subtracting comparator (2,1,3) that feeds the piston: it
/// stays extended. Set: the lever (1,1,2). Reset: the lever (0,1,3), through the repeater
/// (1,1,3) into the comparator's side.
fn memory_cell() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    w.set_block(pos(4, 1, 2), Block::Air {});
    w.set_block(pos(1, 1, 3), Block::Air {});
    for p in [pos(4, 1, 3), pos(4, 1, 4), pos(3, 1, 4), pos(2, 1, 4)] {
        make_wire(&mut w, p);
    }
    make_comparator(
        &mut w,
        pos(2, 1, 3),
        mchprs_blocks::blocks::ComparatorMode::Subtract,
        BlockDirection::South,
    );
    make_repeater(&mut w, pos(1, 1, 3), 1, BlockDirection::West);
    make_lever(&mut w, pos(0, 1, 3));
    w.set_block(pos(5, 1, 2), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_memory_cell);
fn dynamic_memory_cell(backend: TestBackend) {
    let (set, reset) = (pos(1, 1, 2), pos(0, 1, 3));
    let pulse = |at: usize, len: usize, p: BlockPos| [(at, p), (at + len, p)];
    let mut inputs = Vec::new();
    inputs.extend(pulse(0, 3, set));
    inputs.extend(pulse(10, 3, reset));
    inputs.extend(pulse(20, 1, set));
    inputs.extend(pulse(26, 1, reset));
    inputs.extend(pulse(32, 2, set));
    inputs.extend(pulse(32, 6, reset));
    inputs.extend(pulse(44, 1, set));
    inputs.extend(pulse(45, 1, reset));
    check_dynamic(memory_cell(), &inputs, 60, backend);
}

/// An observer-piston clock. The piston (2,1,2) faces east; the observer (3,1,3) watches its
/// head's place (3,1,2) and outputs into the dust (3,1,4), (2,1,4), which a repeater (2,1,3)
/// (input south) carries into the piston. The lever (1,1,4) starts it.
fn observer_clock(sticky: bool) -> TestWorld {
    let mut w = world();
    w.set_block(pos(2, 1, 2), piston(sticky, BlockFacing::East));
    w.set_block(
        pos(3, 1, 3),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    make_wire(&mut w, pos(3, 1, 4));
    make_wire(&mut w, pos(2, 1, 4));
    make_repeater(&mut w, pos(2, 1, 3), 1, BlockDirection::South);
    make_lever(&mut w, pos(1, 1, 4));
    if sticky {
        w.set_block(pos(3, 1, 2), Block::Stone {});
    }
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_observer_clock);
fn dynamic_observer_clock(backend: TestBackend) {
    for sticky in [false, true] {
        let lever = pos(1, 1, 4);
        check_dynamic(
            observer_clock(sticky),
            &[(0, lever), (1, lever), (30, lever), (32, lever)],
            60,
            backend,
        );
    }
}

/// Quasi-connectivity: the wall lever (2,2,3) sits beside the block above the piston.
fn qc_lever() -> TestWorld {
    let mut w = lever_piston(false);
    wall_lever(&mut w, pos(2, 2, 3), pos(2, 2, 4), BlockDirection::North);
    settle(&mut w, 100);
    w
}

/// Quasi-connectivity without an update: the repeater (2,2,4) (input south, from the lever
/// (2,2,5)) powers the stone (2,2,3) beside the block above the piston, and gives the piston
/// no block update. The piston notices when something else updates it (a BUD): the lever
/// (1,1,2) beside it.
fn qc_bud() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(pos(2, 2, 3), Block::Stone {});
    make_repeater(&mut w, pos(2, 2, 4), 1, BlockDirection::South);
    make_lever(&mut w, pos(2, 2, 5));
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_quasi_connectivity);
fn dynamic_quasi_connectivity(backend: TestBackend) {
    let qc = pos(2, 2, 3);
    let mut inputs = flips(pos(1, 1, 2));
    inputs.extend([
        (2, qc),
        (3, qc),
        (10, qc),
        (24, qc),
        (31, qc),
        (32, qc),
        (44, qc),
    ]);
    check_dynamic(qc_lever(), &inputs, 60, backend);

    let qc = pos(2, 2, 5);
    let mut inputs = flips(pos(1, 1, 2));
    inputs.extend([
        (2, qc),
        (3, qc),
        (10, qc),
        (24, qc),
        (31, qc),
        (32, qc),
        (44, qc),
    ]);
    check_dynamic(qc_bud(), &inputs, 60, backend);
}

/// A piston chain: piston A (2,1,2) pushes a redstone block to (4,1,2), beside piston B
/// (5,1,2) facing south, which pushes another redstone block to (5,1,4), beside a repeater
/// (5,1,5) (input north) into a lamp. B's work runs in odd game ticks.
fn piston_chain() -> TestWorld {
    let mut w = lever_piston(false);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    w.set_block(pos(4, 1, 2), Block::Air {});
    w.set_block(pos(5, 1, 2), piston(false, BlockFacing::South));
    w.set_block(pos(5, 1, 3), Block::RedstoneBlock {});
    make_repeater(&mut w, pos(5, 1, 5), 1, BlockDirection::North);
    w.set_block(pos(5, 1, 6), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_piston_chain);
fn dynamic_piston_chain(backend: TestBackend) {
    check_dynamic(piston_chain(), &flips(pos(1, 1, 2)), 50, backend);
}

#[test]
fn dynamic_reset_mid_move() {
    let backend = TestBackend::Redpiler(BackendVariant::Direct);
    check_reset(&piston_chain(), &flips(pos(1, 1, 2)), 30, backend);
    check_reset(
        &memory_cell(),
        &[
            (0, pos(1, 1, 2)),
            (3, pos(1, 1, 2)),
            (10, pos(0, 1, 3)),
            (12, pos(0, 1, 3)),
        ],
        20,
        backend,
    );
    let lever = pos(1, 1, 4);
    check_reset(
        &observer_clock(true),
        &[(0, lever), (1, lever)],
        30,
        backend,
    );
}

/// Components all around a moved redstone block. The sticky piston (2,1,2) faces east and
/// pushes the redstone block (3,1,2) to (4,1,2), under the torch (4,2,2) and the dust
/// (3,2,2) on top of it, watched by the observer (4,1,3) (output into the lamp (4,1,4)),
/// read by the repeater (5,1,2) (input west, into the comparator (6,1,2)) and lit next to
/// the lamp (4,1,1).
fn crowded() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    w.set_block(pos(4, 1, 2), Block::Air {});
    w.set_block(pos(4, 2, 2), Block::RedstoneTorch { lit: true });
    w.set_block(
        pos(3, 2, 2),
        Block::RedstoneWire(mchprs_redstone::wire::make_cross(0)),
    );
    w.set_block(
        pos(4, 1, 3),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    w.set_block(pos(4, 1, 4), Block::RedstoneLamp { lit: false });
    make_repeater(&mut w, pos(5, 1, 2), 1, BlockDirection::West);
    make_comparator(
        &mut w,
        pos(6, 1, 2),
        mchprs_blocks::blocks::ComparatorMode::Compare,
        BlockDirection::West,
    );
    w.set_block(pos(7, 1, 2), Block::RedstoneLamp { lit: false });
    w.set_block(pos(4, 1, 1), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

/// Two pistons whose lines cross. The sticky piston A (2,1,4) faces east (wall lever
/// (1,1,4)) and pushes the redstone block (3,1,4) to (4,1,4); the piston B (4,1,2) faces
/// south (wall lever (4,1,1)) and pushes the stone (4,1,3) down the same column, and with it
/// whatever A left at (4,1,4). Lamps around.
fn crossing() -> TestWorld {
    let mut w = world();
    w.set_block(pos(2, 1, 4), piston(true, BlockFacing::East));
    wall_lever(&mut w, pos(1, 1, 4), pos(0, 1, 4), BlockDirection::East);
    w.set_block(pos(3, 1, 4), Block::RedstoneBlock {});
    w.set_block(pos(4, 1, 2), piston(false, BlockFacing::South));
    wall_lever(&mut w, pos(4, 1, 1), pos(4, 1, 0), BlockDirection::South);
    w.set_block(pos(4, 1, 3), Block::Stone {});
    for p in [pos(4, 1, 6), pos(5, 1, 3), pos(6, 1, 4), pos(3, 1, 5)] {
        w.set_block(p, Block::RedstoneLamp { lit: false });
    }
    make_wire(&mut w, pos(5, 1, 5));
    make_wire(&mut w, pos(6, 1, 5));
    w.set_block(pos(7, 1, 5), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

/// The sticky piston (2,1,2) faces east and moves the observer (3,1,2) (facing north, so it
/// watches the dust (3,1,1), then (4,1,1)) to (4,1,2). The observer's output goes into the
/// lamp (3,1,3), then (4,1,3). The lever (5,1,1) powers the dust.
fn moved_observer() -> TestWorld {
    let mut w = lever_piston(true);
    w.set_block(
        pos(3, 1, 2),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    w.set_block(pos(4, 1, 2), Block::Air {});
    make_wire(&mut w, pos(3, 1, 1));
    make_wire(&mut w, pos(4, 1, 1));
    make_lever(&mut w, pos(5, 1, 1));
    w.set_block(pos(3, 1, 3), Block::RedstoneLamp { lit: false });
    w.set_block(pos(4, 1, 3), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(dynamic_crowded_and_crossing);
fn dynamic_crowded_and_crossing(backend: TestBackend) {
    check_dynamic(crowded(), &flips(pos(1, 1, 2)), 50, backend);
    let (a, b) = (pos(1, 1, 4), pos(4, 1, 1));
    let mut inputs = flips(a);
    inputs.extend([
        (2, b),
        (3, b),
        (9, b),
        (14, b),
        (21, b),
        (22, b),
        (35, b),
        (41, b),
    ]);
    check_dynamic(crossing(), &inputs, 60, backend);
    let mut inputs = flips(pos(1, 1, 2));
    inputs.extend([
        (2, pos(5, 1, 1)),
        (10, pos(5, 1, 1)),
        (13, pos(5, 1, 1)),
        (33, pos(5, 1, 1)),
    ]);
    check_dynamic(moved_observer(), &inputs, 50, backend);
}

// Random lever flips (a fixed seed) on every dynamic world, for longer.
test_all_backends_opt!(dynamic_random_inputs);
fn dynamic_random_inputs(backend: TestBackend) {
    let worlds: Vec<(TestWorld, Vec<BlockPos>)> = vec![
        (push_redstone_block(), vec![pos(1, 1, 2)]),
        (
            push_into_dust(true),
            vec![pos(1, 1, 2), pos(4, 1, 1), pos(3, 1, 4)],
        ),
        (move_components(), vec![pos(1, 1, 2), pos(4, 1, 4)]),
        (memory_cell(), vec![pos(1, 1, 2), pos(0, 1, 3)]),
        (observer_clock(true), vec![pos(1, 1, 4)]),
        (qc_lever(), vec![pos(1, 1, 2), pos(2, 2, 3)]),
        (qc_bud(), vec![pos(1, 1, 2), pos(2, 2, 5)]),
        (piston_chain(), vec![pos(1, 1, 2)]),
        (crowded(), vec![pos(1, 1, 2)]),
        (crossing(), vec![pos(1, 1, 4), pos(4, 1, 1)]),
        (moved_observer(), vec![pos(1, 1, 2), pos(5, 1, 1)]),
    ];
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for (w, levers) in worlds {
        for _ in 0..8 {
            let mut inputs = Vec::new();
            for t in 0..400 {
                // About one flip every 3 ticks, sometimes two in one tick.
                for _ in 0..2 {
                    if next() % 6 == 0 {
                        inputs.push((t, levers[(next() % levers.len() as u64) as usize]));
                    }
                }
            }
            assert_same_as_interpreted(&w, backend, 400, &inputs);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Refusals

fn refused(w: &TestWorld) -> Option<&'static str> {
    mchprs_redpiler::check_supported(w, bounds(w))
        .err()
        .map(|(_, what)| what)
}

#[test]
fn actuator_rules_pick_the_tier() {
    use mchprs_redpiler::pistons::why_not_actuators;
    assert!(!dynamic(&lever_piston(false)));
    assert!(why_not_actuators(&qc_lever(), bounds(&qc_lever()))
        .unwrap()
        .1
        .contains("quasi-connectivity"));
    let mut w = lever_piston(false);
    w.set_block(pos(5, 1, 3), Block::RedstoneLamp { lit: false });
    assert!(why_not_actuators(&w, bounds(&w))
        .unwrap()
        .1
        .contains("next to a block a piston moves"));
    let mut w = lever_piston(false);
    w.set_block(
        pos(2, 1, 1),
        Block::Observer {
            facing: BlockFacing::South,
            powered: false,
        },
    );
    assert!(why_not_actuators(&w, bounds(&w))
        .unwrap()
        .1
        .contains("observer"));
    assert!(dynamic(&w));
}

#[test]
fn refuses_moved_pistons_and_note_blocks() {
    // A piston in front of another.
    let mut w = lever_piston(false);
    w.set_block(pos(4, 1, 2), piston(false, BlockFacing::South));
    let what = refused(&w).unwrap();
    assert!(what.contains("piston"), "{what}");
    // A note block next to a block that moves.
    let mut w = lever_piston(false);
    w.set_block(
        pos(4, 1, 3),
        Block::NoteBlock {
            instrument: mchprs_blocks::blocks::Instrument::Harp,
            note: 0,
            powered: false,
        },
    );
    let what = refused(&w).unwrap();
    assert!(what.contains("note block"), "{what}");
}

#[test]
#[should_panic(expected = "redpiler cannot compile a piston that another piston can move")]
fn compile_panics_on_refused_pistons() {
    let mut w = lever_piston(false);
    w.set_block(pos(4, 1, 2), piston(false, BlockFacing::South));
    let _ = BackendRunner::new(w, TestBackend::Redpiler(BackendVariant::Direct));
}

/// The dynamic test worlds do what their docs say (on the interpreted engine).
#[test]
fn dynamic_worlds_behave_as_described() {
    let trace = |w: TestWorld, inputs: &[(usize, BlockPos)], ticks: usize, at: &[BlockPos]| {
        let mut r = BackendRunner::new(w, TestBackend::Redstone);
        let mut out = Vec::new();
        for t in 0..ticks {
            for &(a, p) in inputs {
                if a == t {
                    r.use_block(p);
                }
            }
            r.tick();
            let mut s = String::new();
            for &p in at {
                s.push(match r.world().get_block(p) {
                    Block::RedstoneLamp { lit: true } => 'L',
                    Block::RedstoneLamp { lit: false } => 'l',
                    Block::Piston { extended: true, .. }
                    | Block::StickyPiston { extended: true, .. } => 'E',
                    Block::Piston { .. } | Block::StickyPiston { .. } => 'r',
                    Block::MovingPiston { .. } => 'm',
                    _ => '?',
                });
            }
            out.push(s);
        }
        out.join(" ")
    };
    // Set at 0 (released at 3): latched until the reset at 10.
    let (set, reset) = (pos(1, 1, 2), pos(0, 1, 3));
    assert_eq!(
        trace(
            memory_cell(),
            &[(0, set), (3, set), (10, reset), (13, reset)],
            16,
            &[pos(2, 1, 2), pos(5, 1, 2)]
        ),
        "El EL EL EL EL EL EL EL EL EL EL mL rL rl rl rl"
    );
    // A clock with a period of 9 redstone ticks.
    let lever = pos(1, 1, 4);
    assert_eq!(
        trace(
            observer_clock(false),
            &[(0, lever), (1, lever)],
            19,
            &[pos(2, 1, 2)]
        ),
        "E m E m E m r m r E m E m E m r m r E"
    );
    // B moves after A; the lamp lights a tick later.
    assert_eq!(
        trace(
            piston_chain(),
            &[(0, pos(1, 1, 2))],
            5,
            &[pos(5, 1, 2), pos(5, 1, 6)]
        ),
        "rl El El EL EL"
    );
    // Powered through quasi-connectivity at 2, but the piston waits for the update at 10.
    assert_eq!(
        trace(
            qc_bud(),
            &[(2, pos(2, 2, 5)), (10, pos(1, 1, 2)), (12, pos(1, 1, 2))],
            14,
            &[pos(2, 1, 2)]
        ),
        "r r r r r r r r r r E E E E"
    );
}
