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
// Refusals

fn refused(w: &TestWorld) -> Option<&'static str> {
    mchprs_redpiler::check_supported(w, bounds(w))
        .err()
        .map(|(_, what)| what)
}

#[test]
fn refuses_quasi_connectivity() {
    // A lever beside the block above the piston.
    let mut w = lever_piston(false);
    w.set_block(pos(2, 2, 4), Block::Sandstone {});
    lever_wall(&mut w, pos(2, 2, 3), BlockDirection::North);
    let what = refused(&w).unwrap();
    assert!(what.contains("quasi-connectivity"), "{what}");
    // A repeater into a solid block beside the block above.
    let mut w = lever_piston(false);
    w.set_block(pos(2, 2, 3), Block::Stone {});
    make_repeater(&mut w, pos(2, 2, 4), 1, BlockDirection::South);
    let what = refused(&w).unwrap();
    assert!(what.contains("quasi-connectivity"), "{what}");
}

#[test]
fn refuses_components_near_moved_blocks() {
    // A lamp beside the block the push lands on.
    let mut w = lever_piston(false);
    w.set_block(pos(5, 1, 3), Block::RedstoneLamp { lit: false });
    let what = refused(&w).unwrap();
    assert!(what.contains("next to a block a piston moves"), "{what}");
    // Dust in the way.
    let mut w = lever_piston(false);
    make_wire(&mut w, pos(5, 1, 2));
    assert!(refused(&w).is_some());
    // A redstone block that would be pushed.
    let mut w = lever_piston(false);
    w.set_block(pos(4, 1, 2), Block::RedstoneBlock {});
    assert!(refused(&w).is_some());
    // A comparator reading a moved block through a solid block.
    let mut w = lever_piston(false);
    w.set_block(pos(5, 1, 3), Block::Stone {});
    make_comparator(
        &mut w,
        pos(5, 1, 4),
        mchprs_blocks::blocks::ComparatorMode::Compare,
        BlockDirection::North,
    );
    let what = refused(&w).unwrap();
    assert!(what.contains("comparator"), "{what}");
}

#[test]
fn refuses_observed_moves() {
    let mut w = lever_piston(false);
    w.set_block(
        pos(3, 2, 2),
        Block::Observer {
            facing: BlockFacing::Down,
            powered: false,
        },
    );
    // The observer sits next to the sweep too, so either reason will do; one two blocks
    // away watching the piston itself is caught as an observer.
    assert!(refused(&w).is_some());
    let mut w = lever_piston(false);
    w.set_block(
        pos(2, 1, 1),
        Block::Observer {
            facing: BlockFacing::South,
            powered: false,
        },
    );
    let what = refused(&w).unwrap();
    assert!(what.contains("observer"), "{what}");
}

#[test]
fn refuses_bud_and_moved_pistons() {
    // Powered but never updated (a /setblock'd lever): the piston waits for an update.
    let mut w = lever_piston(false);
    w.set_block(
        pos(1, 1, 2),
        Block::Lever {
            face: LeverFace::Wall,
            facing: BlockDirection::East,
            powered: true,
        },
    );
    let what = refused(&w).unwrap();
    assert!(what.contains("BUD"), "{what}");
    // A piston in front of another.
    let mut w = lever_piston(false);
    w.set_block(pos(4, 1, 2), piston(false, BlockFacing::South));
    let what = refused(&w).unwrap();
    assert!(what.contains("piston"), "{what}");
}

#[test]
#[should_panic(
    expected = "redpiler cannot compile a redstone component next to a block a piston moves"
)]
fn compile_panics_on_refused_pistons() {
    let mut w = lever_piston(false);
    w.set_block(pos(5, 1, 3), Block::RedstoneLamp { lit: false });
    let _ = BackendRunner::new(w, TestBackend::Redpiler(BackendVariant::Direct));
}
