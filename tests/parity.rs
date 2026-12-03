//! Vanilla-parity features of this fork (see PARITY.md): cauldron comparator overrides, torch
//! burnout, observers, pistons, and the switch that stops stacked dust from conducting.
//! Every behaviour is checked on the interpreted engine and on redpiler (un-optimized and
//! optimized) unless redpiler refuses the world, which is checked too.

mod common;
use common::*;

use mchprs_blocks::blocks::{Block, ComparatorMode, LeverFace, PistonType, Repeater};
use mchprs_blocks::{BlockDirection, BlockFacing, BlockPos};
use mchprs_world::{testing::TestWorld, Parity, World};

fn world() -> TestWorld {
    TestWorld::new(2, 1, 2)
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

// ---------------------------------------------------------------------------------------
// Cauldrons

test_all_backends_opt!(comparator_reads_cauldrons);
fn comparator_reads_cauldrons(backend: TestBackend) {
    // level 0 is the empty cauldron, which used to panic in `get_override`
    for level in 0..=3u8 {
        let mut w = world();
        let cauldron = if level == 0 {
            Block::Cauldron
        } else {
            Block::WaterCauldron { level }
        };
        w.set_block(pos(1, 1, 1), cauldron);
        // comparator input on its west side, output east into a repeater
        make_comparator(&mut w, pos(2, 1, 1), ComparatorMode::Compare, BlockDirection::West);
        make_wire(&mut w, pos(3, 1, 1));
        make_repeater(&mut w, pos(4, 1, 1), 1, BlockDirection::West);
        settle(&mut w, 100);
        let runner = BackendRunner::new(w, backend);
        assert_eq!(runner.powered(pos(2, 1, 1)), level > 0, "level {level}");
        assert_eq!(runner.powered(pos(4, 1, 1)), level > 0, "level {level}");
        if !matches!(backend, TestBackend::RedpilerOptimized(_)) {
            assert_eq!(runner.wire_power(pos(3, 1, 1)), level, "level {level}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Torch burnout

/// Lever at (0,2,0) -> dust (1,1,0) -> block (2,1,0) -> torch (2,2,0) -> dust (3,2,0).
fn torch_world(parity: Parity) -> TestWorld {
    let mut w = world();
    w.redstone.parity = parity;
    make_lever(&mut w, pos(0, 2, 0));
    make_wire(&mut w, pos(1, 1, 0));
    place_on_block(&mut w, pos(2, 2, 0), Block::RedstoneTorch { lit: true });
    w.set_block(pos(3, 1, 0), Block::Sandstone {});
    w.set_block(pos(3, 2, 0), Block::RedstoneWire(mchprs_redstone::wire::make_cross(0)));
    settle(&mut w, 100);
    w
}

/// Toggles the lever on for 2 rt and off for 2 rt, `cycles` times, then leaves it off for
/// `tail` rt. Returns the torch state after every tick.
fn drive_torch(runner: &mut BackendRunner, cycles: usize, tail: usize) -> Vec<bool> {
    let lever = pos(0, 2, 0);
    let torch = pos(2, 2, 0);
    let mut trace = Vec::new();
    for _ in 0..cycles {
        runner.use_block(lever);
        for _ in 0..2 {
            runner.tick();
            trace.push(runner.powered(torch));
        }
        runner.use_block(lever);
        for _ in 0..2 {
            runner.tick();
            trace.push(runner.powered(torch));
        }
    }
    for _ in 0..tail {
        runner.tick();
        trace.push(runner.powered(torch));
    }
    trace
}

/// The torch trace without burnout: off in the first tick of each cycle's 2 rt "on" phase
/// after the 1 rt torch delay, i.e. pattern [off, off, on, on] per cycle, then on.
fn no_burnout_trace(cycles: usize, tail: usize) -> Vec<bool> {
    let mut v = Vec::new();
    for _ in 0..cycles {
        v.extend([false, false, true, true]);
    }
    v.extend(std::iter::repeat_n(true, tail));
    v
}

test_all_backends_opt!(torch_burnout_off_by_default);
fn torch_burnout_off_by_default(backend: TestBackend) {
    let mut runner = BackendRunner::new(torch_world(Parity::LEGACY), backend);
    assert!(runner.powered(pos(2, 2, 0)));
    let trace = drive_torch(&mut runner, 12, 100);
    assert_eq!(trace, no_burnout_trace(12, 100));
}

test_all_backends_opt!(torch_seven_toggles_do_not_burn_out);
fn torch_seven_toggles_do_not_burn_out(backend: TestBackend) {
    let mut runner = BackendRunner::new(torch_world(Parity::VANILLA), backend);
    let trace = drive_torch(&mut runner, 7, 100);
    assert_eq!(trace, no_burnout_trace(7, 100));
}

test_all_backends_opt!(torch_burns_out_on_eighth_toggle);
fn torch_burns_out_on_eighth_toggle(backend: TestBackend) {
    let mut runner = BackendRunner::new(torch_world(Parity::VANILLA), backend);
    let trace = drive_torch(&mut runner, 12, 120);
    // The 8th turn-off is in tick 4*7+1 = 29 (index 28); turn-offs 1..8 span 28 rt <= 30 rt.
    // From then on the torch stays off: the lever no longer turns it back on. 80 rt after the
    // burnout (tick 29 + 80 = 109, index 108) it re-checks: the lever is off by then (the
    // cycles end at tick 48) and the turn-offs are older than 30 rt, so it lights again.
    let mut expected = no_burnout_trace(7, 0);
    expected.extend(std::iter::repeat_n(false, 108 - expected.len()));
    expected.extend(std::iter::repeat_n(true, 12 * 4 + 120 - 108));
    assert_eq!(trace, expected);
    // Dust behind the torch follows it.
    if !matches!(backend, TestBackend::RedpilerOptimized(_)) {
        assert_eq!(runner.wire_power(pos(3, 2, 0)), 15);
    }
}

test_all_backends_opt!(torch_burnt_out_waits_for_input_to_clear);
fn torch_burnt_out_waits_for_input_to_clear(backend: TestBackend) {
    let mut runner = BackendRunner::new(torch_world(Parity::VANILLA), backend);
    let mut trace = drive_torch(&mut runner, 8, 0);
    // Burnt out in tick 29; leave the lever ON across the re-check at tick 109.
    runner.use_block(pos(0, 2, 0));
    trace.extend(runner.trace(90, |r| r.powered(pos(2, 2, 0))).into_iter().skip(1));
    assert!(trace[28..].iter().all(|on| !on), "{trace:?}");
    // Lever off: an ordinary update lights it 1 rt later.
    runner.use_block(pos(0, 2, 0));
    assert!(!runner.powered(pos(2, 2, 0)));
    runner.tick();
    assert!(runner.powered(pos(2, 2, 0)));
}

#[test]
#[should_panic(expected = "needs the world clock")]
fn torch_burnout_needs_the_clock() {
    // A world driven without `tick_world` has no clock: burnout refuses loudly.
    let mut w = torch_world(Parity::LEGACY);
    w.redstone.parity = Parity::VANILLA;
    w.redstone.clock = None;
    let lever = pos(0, 2, 0);
    mchprs_redstone::on_use(w.get_block(lever), &mut w, lever);
    let entry = w.to_be_ticked.remove(0);
    mchprs_redstone::tick(w.get_block(entry.pos), &mut w, entry.pos);
}

// ---------------------------------------------------------------------------------------
// Observers

/// Lever (0,1,1) -> dust (1,1,1) watched by an observer at (1,1,2) facing north; its back
/// (south) powers a lamp at (1,1,3).
fn observer_world() -> TestWorld {
    let mut w = world();
    make_lever(&mut w, pos(0, 1, 1));
    make_wire(&mut w, pos(1, 1, 1));
    w.set_block(
        pos(1, 1, 2),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    w.set_block(pos(1, 1, 3), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(observer_pulses_when_watched_block_changes);
fn observer_pulses_when_watched_block_changes(backend: TestBackend) {
    let mut runner = BackendRunner::new(observer_world(), backend);
    let observer = pos(1, 1, 2);
    let lamp = pos(1, 1, 3);
    assert!(!runner.powered(observer));
    runner.use_block(pos(0, 1, 1));
    // 1 rt later the observer is on for 1 rt; the lamp turns on at once and off 2 rt after.
    let obs = runner.trace(6, |r| r.powered(observer));
    assert_eq!(obs, [false, true, false, false, false, false, false]);
    let mut runner = BackendRunner::new(observer_world(), backend);
    runner.use_block(pos(0, 1, 1));
    let lamp_trace = runner.trace(6, |r| r.powered(lamp));
    assert_eq!(lamp_trace, [false, true, true, true, false, false, false]);
    // Turning the lever off changes the dust again: another pulse.
    runner.use_block(pos(0, 1, 1));
    let obs = runner.trace(3, |r| r.powered(observer));
    assert_eq!(obs, [false, true, false, false]);
}

test_all_backends_opt!(observer_chain_and_strong_power);
fn observer_chain_and_strong_power(backend: TestBackend) {
    // O1 (1,1,2) watches the dust at (1,1,1). O2 at (1,1,3) faces north and watches O1. O2's
    // back strongly powers the sandstone at (1,1,4), which feeds a repeater at (1,1,5).
    let mut w = observer_world();
    w.set_block(
        pos(1, 1, 3),
        Block::Observer {
            facing: BlockFacing::North,
            powered: false,
        },
    );
    w.set_block(pos(1, 1, 4), Block::Sandstone {});
    make_repeater(&mut w, pos(1, 1, 5), 1, BlockDirection::North);
    settle(&mut w, 100);
    let mut runner = BackendRunner::new(w, backend);
    runner.use_block(pos(0, 1, 1));
    let t = runner.trace(6, |r| {
        (
            r.powered(pos(1, 1, 2)),
            r.powered(pos(1, 1, 3)),
            r.powered(pos(1, 1, 5)),
        )
    });
    let col = |i: usize| -> Vec<bool> {
        t.iter()
            .map(|x| [x.0, x.1, x.2][i])
            .collect()
    };
    assert_eq!(col(0), [false, true, false, false, false, false, false]);
    // O2 sees O1 turn on (tick 1) and pulses in tick 2; O1 turning off in tick 2 is ignored
    // because O2 is powered or already scheduled then. The repeater follows 1 rt later.
    assert_eq!(col(1), [false, false, true, false, false, false, false]);
    assert_eq!(col(2), [false, false, false, true, false, false, false]);
}

test_all_backends_opt!(observer_on_comparator_side);
fn observer_on_comparator_side(backend: TestBackend) {
    // Vanilla comparators read a signal source's direct power on their sides. A redstone
    // block feeds the subtracting comparator at (2,1,2) (input west); the observer at (2,1,1)
    // faces north (watching a lamp), so its back faces the comparator's north side.
    //
    // A 1 rt observer pulse cannot be seen this way: the observer schedules its off tick
    // before the comparator schedules its tick, so both run in the same tick, observer first,
    // and the comparator never sees it. So the observer starts powered with no pending tick
    // (as after a /setblock). Vanilla observers ignore changes while they are
    // powered, so it stays stuck on and holds the comparator off even when the lamp changes.
    for stuck in [false, true] {
        let mut w = world();
        w.set_block(pos(1, 1, 2), Block::RedstoneBlock {});
        make_comparator(&mut w, pos(2, 1, 2), ComparatorMode::Subtract, BlockDirection::West);
        w.set_block(
            pos(2, 1, 1),
            Block::Observer {
                facing: BlockFacing::North,
                powered: stuck,
            },
        );
        w.set_block(pos(2, 1, 0), Block::RedstoneLamp { lit: false });
        make_lever(&mut w, pos(3, 1, 0));
        settle(&mut w, 100);
        let mut runner = BackendRunner::new(w, backend);
        runner.use_block(pos(3, 1, 0));
        let t = runner.trace(4, |r| (r.powered(pos(2, 1, 1)), r.powered(pos(2, 1, 2))));
        if stuck {
            assert_eq!(t, [(true, false); 5]);
        } else {
            // the unstuck observer pulses in tick 1; the comparator stays on throughout
            assert_eq!(
                t,
                [(false, true), (true, true), (false, true), (false, true), (false, true)]
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// Stacked dust

/// Lever (0,1,0) -> dust W1 (1,1,0) on sandstone; dust W2 (1,2,0) directly on W1; a repeater
/// at (2,2,0) reads W2 and lights a lamp at (3,2,0).
fn stacked_dust_world(parity: Parity) -> TestWorld {
    let mut w = world();
    w.redstone.parity = parity;
    make_lever(&mut w, pos(0, 1, 0));
    make_wire(&mut w, pos(1, 1, 0));
    w.set_block(pos(1, 2, 0), Block::RedstoneWire(mchprs_redstone::wire::make_cross(0)));
    w.set_block(
        pos(2, 2, 0),
        Block::Repeater(Repeater {
            delay: 1,
            facing: BlockDirection::West,
            ..Default::default()
        }),
    );
    w.set_block(pos(3, 2, 0), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    w
}

test_all_backends_opt!(stacked_dust_conducts_by_default);
fn stacked_dust_conducts_by_default(backend: TestBackend) {
    let mut runner = BackendRunner::new(stacked_dust_world(Parity::LEGACY), backend);
    runner.use_block(pos(0, 1, 0));
    runner.tickn(3);
    assert!(runner.powered(pos(3, 2, 0)));
    if !matches!(backend, TestBackend::RedpilerOptimized(_)) {
        assert_eq!(runner.wire_power(pos(1, 2, 0)), 14);
    }
}

test_all_backends_opt!(stacked_dust_isolated_in_vanilla_mode);
fn stacked_dust_isolated_in_vanilla_mode(backend: TestBackend) {
    let mut runner = BackendRunner::new(stacked_dust_world(Parity::VANILLA), backend);
    runner.use_block(pos(0, 1, 0));
    runner.tickn(3);
    assert!(!runner.powered(pos(3, 2, 0)));
    if !matches!(backend, TestBackend::RedpilerOptimized(_)) {
        assert_eq!(runner.wire_power(pos(1, 1, 0)), 15);
        assert_eq!(runner.wire_power(pos(1, 2, 0)), 0);
    }
}

// ---------------------------------------------------------------------------------------
// Pistons (interpreted engine; tests/pistons.rs compares redpiler with it)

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

/// Piston at (2,1,2) facing east, lever on its west side at (1,1,2) (wall lever on the
/// sandstone at (0,1,2)). Returns the world.
fn piston_world(sticky: bool) -> TestWorld {
    let mut w = world();
    w.set_block(pos(2, 1, 2), piston(sticky, BlockFacing::East));
    w.set_block(pos(0, 1, 2), Block::Sandstone {});
    lever_wall(&mut w, pos(1, 1, 2), BlockDirection::East);
    w
}

fn run_interp(w: TestWorld) -> BackendRunner {
    BackendRunner::new(w, TestBackend::Redstone)
}

#[test]
fn piston_pushes_redstone_block() {
    let mut w = piston_world(false);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    // A lamp beside the redstone block's destination (4,1,2).
    w.set_block(pos(4, 1, 3), Block::RedstoneLamp { lit: false });
    settle(&mut w, 100);
    let mut r = run_interp(w);
    assert!(!r.powered(pos(4, 1, 3)));
    r.use_block(pos(1, 1, 2));
    // A player's lever flip queues the piston action, which runs in the block-event phase of
    // the next game tick (even, the first half of redstone tick 1). The blocks travel for
    // 2 game ticks and land in the following one: the first game tick of redstone tick 2.
    r.tick();
    assert!(matches!(r.block(pos(2, 1, 2)), Block::Piston { extended: true, .. }));
    assert!(matches!(r.block(pos(3, 1, 2)), Block::MovingPiston { .. }));
    assert!(matches!(r.block(pos(4, 1, 2)), Block::MovingPiston { .. }));
    assert!(!r.powered(pos(4, 1, 3)));
    r.tick();
    assert_eq!(
        r.block(pos(3, 1, 2)),
        Block::PistonHead {
            ty: PistonType::Normal,
            facing: BlockFacing::East,
            short: false
        }
    );
    assert_eq!(r.block(pos(4, 1, 2)), Block::RedstoneBlock {});
    assert!(r.powered(pos(4, 1, 3)));
    // Lever off: the head retracts, the redstone block stays.
    r.use_block(pos(1, 1, 2));
    r.tickn(2);
    assert_eq!(r.block(pos(2, 1, 2)), piston(false, BlockFacing::East));
    assert_eq!(r.block(pos(3, 1, 2)), Block::Air);
    assert_eq!(r.block(pos(4, 1, 2)), Block::RedstoneBlock {});
}

#[test]
fn piston_moving_state_between_ticks() {
    // A piston powered from a scheduled tick (a repeater) starts moving in that tick and its
    // blocks land in the next one.
    let mut w = world();
    w.set_block(pos(3, 1, 2), piston(false, BlockFacing::East));
    w.set_block(pos(4, 1, 2), Block::Stone {});
    make_lever(&mut w, pos(1, 1, 2));
    make_repeater(&mut w, pos(2, 1, 2), 1, BlockDirection::West);
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(1, 1, 2));
    r.tick(); // repeater on, piston queues and runs its event in this tick
    assert!(r.powered(pos(2, 1, 2)));
    assert!(matches!(
        r.block(pos(3, 1, 2)),
        Block::Piston { extended: true, .. }
    ));
    assert!(matches!(r.block(pos(4, 1, 2)), Block::MovingPiston { .. }));
    assert!(matches!(r.block(pos(5, 1, 2)), Block::MovingPiston { .. }));
    r.tick();
    assert_eq!(r.block(pos(5, 1, 2)), Block::Stone {});
    assert!(matches!(r.block(pos(4, 1, 2)), Block::PistonHead { .. }));
}

#[test]
fn sticky_piston_pulls_block_back() {
    let mut w = piston_world(true);
    w.set_block(pos(3, 1, 2), Block::Stone {});
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(1, 1, 2));
    r.tickn(2);
    assert_eq!(r.block(pos(4, 1, 2)), Block::Stone {});
    r.use_block(pos(1, 1, 2));
    r.tickn(2);
    assert_eq!(r.block(pos(3, 1, 2)), Block::Stone {});
    assert_eq!(r.block(pos(4, 1, 2)), Block::Air);
    assert_eq!(r.block(pos(2, 1, 2)), piston(true, BlockFacing::East));
}

#[test]
fn piston_push_limit_is_twelve() {
    for n in [12, 13] {
        let mut w = piston_world(false);
        for i in 0..n {
            w.set_block(pos(3 + i, 1, 2), Block::Stone {});
        }
        settle(&mut w, 100);
        let mut r = run_interp(w);
        r.use_block(pos(1, 1, 2));
        r.tickn(2);
        let extended = matches!(r.block(pos(2, 1, 2)), Block::Piston { extended: true, .. });
        assert_eq!(extended, n == 12, "{n} blocks");
        if n == 12 {
            assert_eq!(r.block(pos(3 + 12, 1, 2)), Block::Stone {});
        }
    }
}

#[test]
fn piston_blocked_by_obsidian_and_containers() {
    for blocker in [
        Block::Obsidian,
        Block::Barrel {
            facing: BlockFacing::Up,
            open: false,
        },
    ] {
        let mut w = piston_world(false);
        w.set_block(pos(3, 1, 2), Block::Stone {});
        w.set_block(pos(4, 1, 2), blocker);
        settle(&mut w, 100);
        let mut r = run_interp(w);
        r.use_block(pos(1, 1, 2));
        r.tickn(3);
        assert_eq!(r.block(pos(2, 1, 2)), piston(false, BlockFacing::East));
        assert_eq!(r.block(pos(3, 1, 2)), Block::Stone {});
    }
}

#[test]
fn piston_destroys_dust_and_pushes_past_it() {
    let mut w = piston_world(false);
    w.set_block(pos(3, 1, 2), Block::Stone {});
    make_wire(&mut w, pos(4, 1, 2));
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(1, 1, 2));
    r.tickn(2);
    assert_eq!(r.block(pos(4, 1, 2)), Block::Stone {});
}

#[test]
fn piston_quasi_connectivity_and_bud() {
    // Piston at (2,1,2) facing east. A lever at (2,2,3) is beside the block ABOVE the piston
    // (2,2,2), not beside the piston: vanilla powers the piston anyway (quasi-connectivity).
    // The lever is switched on without block updates (a /setblock): the piston is powered but
    // does not notice (a BUD) until something updates it.
    let mut w = world();
    w.set_block(pos(2, 1, 2), piston(false, BlockFacing::East));
    w.set_block(pos(2, 2, 4), Block::Sandstone {});
    lever_wall(&mut w, pos(2, 2, 3), BlockDirection::North);
    settle(&mut w, 100);
    let mut r = run_interp(w);
    assert!(mchprs_redstone::piston::is_powered(r.world(), pos(2, 1, 2), BlockFacing::East) == false);
    let mut w = r.world().clone();
    w.set_block(
        pos(2, 2, 3),
        Block::Lever {
            face: LeverFace::Wall,
            facing: BlockDirection::North,
            powered: true,
        },
    );
    assert!(mchprs_redstone::piston::is_powered(&w, pos(2, 1, 2), BlockFacing::East));
    r = run_interp(w);
    r.tickn(5);
    assert_eq!(r.block(pos(2, 1, 2)), piston(false, BlockFacing::East), "BUD: no update yet");
    // Any block update next to the piston wakes it.
    let mut w = r.world().clone();
    w.set_block(pos(2, 1, 1), Block::Stone {});
    mchprs_redstone::update_neighbors_at(&mut w, pos(2, 1, 1));
    r = run_interp(w);
    r.tickn(2);
    assert!(matches!(r.block(pos(2, 1, 2)), Block::Piston { extended: true, .. }));
}

#[test]
fn piston_ignores_power_on_its_face() {
    // A redstone block in front of the piston does not power it.
    let mut w = world();
    w.set_block(pos(2, 1, 2), piston(false, BlockFacing::East));
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.tickn(3);
    assert_eq!(r.block(pos(2, 1, 2)), piston(false, BlockFacing::East));
}

#[test]
fn observer_pulse_makes_sticky_piston_drop_its_block() {
    // A 1 rt observer pulse: the sticky piston starts extending, then retracts while the head
    // is still moving, so the block it pushed is left behind (vanilla "block dropping").
    // Lever (0,1,2) -> dust (1,1,2) watched by an observer at (1,1,3) facing north, whose back
    // powers the sticky piston at (1,1,4) facing south, with stone in front at (1,1,5).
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
    let mut r = run_interp(w);
    r.use_block(pos(0, 1, 2));
    r.tickn(6);
    assert_eq!(r.block(pos(1, 1, 4)), piston(true, BlockFacing::South));
    assert_eq!(r.block(pos(1, 1, 5)), Block::Air);
    assert_eq!(r.block(pos(1, 1, 6)), Block::Stone {});
}

#[test]
fn sticky_piston_long_pulse_pulls_block_back() {
    // Same as above but a 2 rt pulse from a lever: the block comes back.
    let mut w = world();
    w.set_block(pos(1, 1, 4), piston(true, BlockFacing::South));
    w.set_block(pos(1, 1, 5), Block::Stone {});
    make_lever(&mut w, pos(2, 1, 4));
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(2, 1, 4));
    r.tickn(2);
    r.use_block(pos(2, 1, 4));
    r.tickn(3);
    assert_eq!(r.block(pos(1, 1, 5)), Block::Stone {});
    assert_eq!(r.block(pos(1, 1, 6)), Block::Air);
}

#[test]
fn moved_observer_fires() {
    // A piston moves an observer; the observer pulses after it lands. It lands in the moving-
    // block phase of redstone tick 2's even game tick and schedules its pulse 1 rt later.
    let mut w = piston_world(false);
    w.set_block(
        pos(3, 1, 2),
        Block::Observer {
            facing: BlockFacing::East,
            powered: false,
        },
    );
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(1, 1, 2));
    r.tick();
    assert!(matches!(r.block(pos(4, 1, 2)), Block::MovingPiston { .. }));
    let t = r.trace(3, |r| matches!(r.block(pos(4, 1, 2)), Block::Observer { powered: true, .. }));
    assert!(matches!(r.block(pos(4, 1, 2)), Block::Observer { .. }));
    assert_eq!(t, [false, false, true, false]);
}

#[test]
fn redpiler_check_supported_reports_pistons() {
    // Redpiler runs pistons (tests/pistons.rs), except pistons that can move pistons and a
    // few other cases (PARITY.md, section 5).
    let bounds = (pos(0, 0, 0), pos(31, 15, 31));
    assert_eq!(mchprs_redpiler::check_supported(&piston_world(true), bounds), Ok(()));
    let mut w = piston_world(true);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    assert_eq!(mchprs_redpiler::check_supported(&w, bounds), Ok(()));
    w.set_block(pos(4, 1, 2), piston(false, BlockFacing::South));
    assert!(mchprs_redpiler::check_supported(&w, bounds).is_err());
    assert_eq!(mchprs_redpiler::check_supported(&observer_world(), bounds), Ok(()));
}

#[test]
fn piston_chain_runs_on_odd_game_ticks() {
    // Piston A (2,1,2) pushes a redstone block to (4,1,2), beside piston B (5,1,2), which faces
    // south and pushes another redstone block to (5,1,4), beside a repeater at (5,1,5).
    // A's block lands in the moving-block phase of game tick 4 (redstone tick 2, even half);
    // B's action then runs in game tick 5 (odd), its block lands in game tick 7 (odd, redstone
    // tick 3), and the repeater it powers is due in game tick 9 (odd, redstone tick 4).
    let mut w = piston_world(false);
    w.set_block(pos(3, 1, 2), Block::RedstoneBlock {});
    w.set_block(pos(5, 1, 2), piston(false, BlockFacing::South));
    w.set_block(pos(5, 1, 3), Block::RedstoneBlock {});
    make_repeater(&mut w, pos(5, 1, 5), 1, BlockDirection::North);
    settle(&mut w, 100);
    let mut r = run_interp(w);
    r.use_block(pos(1, 1, 2));
    r.tickn(2);
    assert_eq!(r.block(pos(4, 1, 2)), Block::RedstoneBlock {});
    assert!(matches!(r.block(pos(5, 1, 2)), Block::Piston { extended: true, .. }));
    assert!(matches!(r.block(pos(5, 1, 4)), Block::MovingPiston { .. }));
    r.tick();
    assert_eq!(r.block(pos(5, 1, 4)), Block::RedstoneBlock {});
    assert!(!r.powered(pos(5, 1, 5)));
    assert_eq!(r.world().redstone.odd_ticks, vec![pos(5, 1, 5)]);
    r.tick();
    assert!(r.powered(pos(5, 1, 5)));
    assert!(r.world().redstone.odd_ticks.is_empty());
}

// ---------------------------------------------------------------------------------------
// Race detection (PARITY.md, section B)

/// Lever (0,1,0) feeds two repeaters in the same update: R2 (3,1,0), input west, into R3
/// (4,1,0); and R1 (3,1,1), input south (via dust (2,1,1), (2,1,2), (3,1,2)), whose output is
/// R2's side. Both are due in the same tick at the same priority (both face a diode). If R1
/// runs first, R2 is locked off; if R2 runs first it turns on and is then locked on.
fn race_world() -> TestWorld {
    let mut w = world();
    make_lever(&mut w, pos(0, 1, 0));
    for p in [pos(1, 1, 0), pos(2, 1, 0), pos(2, 1, 1), pos(2, 1, 2), pos(3, 1, 2)] {
        make_wire(&mut w, p);
    }
    make_repeater(&mut w, pos(3, 1, 0), 1, BlockDirection::West);
    make_repeater(&mut w, pos(4, 1, 0), 1, BlockDirection::West);
    make_repeater(&mut w, pos(3, 1, 1), 1, BlockDirection::South);
    settle(&mut w, 100);
    w
}

#[test]
fn race_detector_flags_order_dependent_ticks() {
    let mut w = race_world();
    w.redstone.check_races = true;
    let mut r = run_interp(w);
    r.use_block(pos(0, 1, 0));
    r.tickn(3);
    let races = &r.world().redstone.races;
    assert_eq!(races.len(), 1, "{races:?}");
    let mut p = races[0].positions.clone();
    p.sort_by_key(|p| (p.x, p.y, p.z));
    assert_eq!(p, vec![pos(3, 1, 0), pos(3, 1, 1)]);
}

#[test]
fn race_detector_is_quiet_and_changes_nothing_without_races() {
    // Same tick, same priority, but independent: two separate repeater lines from one lever.
    let build = |check: bool| {
        let mut w = world();
        make_lever(&mut w, pos(0, 1, 0));
        make_wire(&mut w, pos(1, 1, 0));
        make_wire(&mut w, pos(1, 1, 1));
        make_repeater(&mut w, pos(2, 1, 0), 1, BlockDirection::West);
        make_repeater(&mut w, pos(2, 1, 1), 1, BlockDirection::West);
        make_repeater(&mut w, pos(3, 1, 0), 1, BlockDirection::West);
        make_repeater(&mut w, pos(3, 1, 1), 1, BlockDirection::West);
        settle(&mut w, 100);
        w.redstone.check_races = check;
        let mut r = run_interp(w);
        let mut states = Vec::new();
        for k in 0..12 {
            if k % 3 == 0 {
                r.use_block(pos(0, 1, 0));
            }
            r.tick();
            states.push([pos(2, 1, 0), pos(2, 1, 1), pos(3, 1, 0), pos(3, 1, 1)].map(|p| r.powered(p)));
        }
        (states, r.world().redstone.races.clone(), r.world().to_be_ticked.len())
    };
    let (plain, _, pending_plain) = build(false);
    let (checked, races, pending_checked) = build(true);
    assert!(races.is_empty(), "{races:?}");
    assert_eq!(plain, checked);
    assert_eq!(pending_plain, pending_checked);
}

#[test]
fn race_detector_keeps_scheduling_order_result() {
    // The race world behaves the same with and without checking.
    let run = |check: bool| {
        let mut w = race_world();
        w.redstone.check_races = check;
        let mut r = run_interp(w);
        r.use_block(pos(0, 1, 0));
        r.trace(4, |r| [pos(3, 1, 0), pos(3, 1, 1), pos(4, 1, 0)].map(|p| r.powered(p)))
    };
    assert_eq!(run(false), run(true));
}
