//! The torch turn-off log of redpiler (`Compiler::log_torch_offs`, `drain_torch_offs`): what it
//! reports must be exactly what the interpreted engine shows, a lit torch going unlit in a
//! tick, torch by torch and tick by tick. Torch burnout (vanilla: 8 turn-offs within 30 rt)
//! can then be measured at redpiler speed.

mod common;
use common::*;

use mchprs_blocks::blocks::{Block, LeverFace};
use mchprs_blocks::{BlockDirection, BlockFacing, BlockPos};
use mchprs_redpiler::BackendVariant;
use mchprs_world::{testing::TestWorld, Parity, World};

const DIRECT: TestBackend = TestBackend::Redpiler(BackendVariant::Direct);
const DIRECT_OPT: TestBackend = TestBackend::RedpilerOptimized(BackendVariant::Direct);

/// Two levers and five torches. Lever A (0,2,0) drives a chain of three inverters that
/// climbs east: torches at (2,2,0), (4,3,0) and (6,4,0). Lever B (0,2,4) drives one inverter,
/// the torch at (2,2,4). A wall torch on the east side of the block at (7,4,2) is a NOR of
/// the last chain torch (dust that ends at the block from the north) and of lever B's torch,
/// taken up through a repeater so that the two arrive apart (dust that ends at the block
/// from the south).
fn circuit(parity: Parity) -> (TestWorld, [BlockPos; 2], Vec<BlockPos>) {
    let mut w = TestWorld::new(2, 1, 2);
    w.redstone.parity = parity;
    let (a, b) = (pos(0, 2, 0), pos(0, 2, 4));
    for (lever, z) in [(a, 0), (b, 4)] {
        make_lever(&mut w, lever);
        make_wire(&mut w, pos(1, 1, z));
        place_on_block(&mut w, pos(2, 2, z), Block::RedstoneTorch { lit: true });
        make_wire(&mut w, pos(3, 2, z));
    }
    // the chain on lever A
    place_on_block(&mut w, pos(4, 3, 0), Block::RedstoneTorch { lit: false });
    make_wire(&mut w, pos(5, 3, 0));
    place_on_block(&mut w, pos(6, 4, 0), Block::RedstoneTorch { lit: true });
    // dust powers the block it ends at: the chain's from the north
    make_wire(&mut w, pos(7, 4, 0));
    make_wire(&mut w, pos(7, 4, 1));
    w.set_block(pos(7, 4, 2), Block::Sandstone {});
    // lever B's torch, delayed and brought to the NOR's block from the south
    make_repeater(&mut w, pos(4, 2, 4), 3, BlockDirection::West);
    make_wire(&mut w, pos(5, 2, 4));
    make_wire(&mut w, pos(6, 3, 4));
    make_wire(&mut w, pos(7, 4, 4));
    make_wire(&mut w, pos(7, 4, 3));
    w.set_block(
        pos(8, 4, 2),
        Block::RedstoneWallTorch {
            lit: false,
            facing: BlockDirection::East,
        },
    );
    make_wire(&mut w, pos(9, 4, 2));
    settle(&mut w, 200);
    let torches = torches(&w);
    assert_eq!(torches.len(), 5);
    (w, [a, b], torches)
}

fn torches(w: &TestWorld) -> Vec<BlockPos> {
    let mut v = Vec::new();
    for x in 0..w.x_size * 16 {
        for y in 0..w.y_size * 16 {
            for z in 0..w.z_size * 16 {
                let p = pos(x, y, z);
                if lit(w, p).is_some() {
                    v.push(p);
                }
            }
        }
    }
    v
}

fn lit(w: &TestWorld, p: BlockPos) -> Option<bool> {
    match w.get_block(p) {
        Block::RedstoneTorch { lit } | Block::RedstoneWallTorch { lit, .. } => Some(lit),
        _ => None,
    }
}

/// Which levers flip before each tick: a fixed pseudo-random train with pulses of 1 rt and
/// more, dense enough to reach 8 turn-offs within 30 rt.
fn stimulus(ticks: usize) -> Vec<[bool; 2]> {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    (0..ticks)
        .map(|t| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // lever A in bursts: fast for 60 rt, quiet for 40 rt
            let a = if t % 100 < 60 { x & 3 != 0 } else { x & 31 == 0 };
            [a, (x >> 8) & 7 == 0]
        })
        .collect()
}

/// The turn-offs on the interpreted engine: (tick, torch), by tick and then by position.
fn interpreted(mut w: TestWorld, levers: [BlockPos; 2], torches: &[BlockPos], stim: &[[bool; 2]]) -> Vec<(u64, BlockPos)> {
    let mut offs = Vec::new();
    for (t, flips) in stim.iter().enumerate() {
        for (lever, flip) in levers.iter().zip(flips) {
            if *flip {
                mchprs_redstone::on_use(w.get_block(*lever), &mut w, *lever);
            }
        }
        let before: Vec<bool> = torches.iter().map(|&p| lit(&w, p).unwrap()).collect();
        mchprs_redstone::tick_world(&mut w);
        for (&p, was) in torches.iter().zip(before) {
            if was && !lit(&w, p).unwrap() {
                offs.push((t as u64, p));
            }
        }
    }
    offs
}

/// The same run on redpiler with the log on, drained every `drain_every` ticks.
fn logged(w: TestWorld, levers: [BlockPos; 2], stim: &[[bool; 2]], drain_every: usize) -> Vec<(u64, BlockPos)> {
    let mut r = BackendRunner::new(w, DIRECT);
    assert!(r.log_torch_offs(true), "an un-optimized compile without pistons logs torches");
    let mut offs = Vec::new();
    for (t, flips) in stim.iter().enumerate() {
        for (lever, flip) in levers.iter().zip(flips) {
            if *flip {
                r.use_block(*lever);
            }
        }
        r.tick();
        if (t + 1) % drain_every == 0 {
            offs.extend(r.drain_torch_offs());
        }
    }
    offs.extend(r.drain_torch_offs());
    assert!(r.drain_torch_offs().is_empty(), "a drain empties the log");
    // oldest first; within a tick the order is the backend's
    assert!(offs.windows(2).all(|w| w[0].1 <= w[1].1));
    let mut offs: Vec<(u64, BlockPos)> = offs.into_iter().map(|(p, t)| (t, p)).collect();
    offs.sort_by_key(|&(t, p)| (t, p.x, p.y, p.z));
    offs
}

/// Most turn-offs of one torch within 30 rt (the vanilla burnout count).
fn most_in_window(offs: &[(u64, BlockPos)]) -> usize {
    let mut most = 0;
    for (i, &(t, p)) in offs.iter().enumerate() {
        let n = offs[..=i].iter().filter(|&&(u, q)| q == p && t - u <= 30).count();
        most = most.max(n);
    }
    most
}

#[test]
fn log_equals_the_interpreted_engine() {
    let stim = stimulus(1500);
    let (w, levers, torches) = circuit(Parity::LEGACY);
    let want = interpreted(w.clone(), levers, &torches, &stim);
    // the run has to be worth measuring: every torch turns off, most of them often, and one
    // goes past the vanilla limit (this engine mode has no burnout, so it keeps toggling)
    let per_torch: Vec<usize> = torches.iter().map(|&p| want.iter().filter(|&&(_, q)| q == p).count()).collect();
    assert!(per_torch.iter().all(|&n| n >= 3), "a torch is too quiet: {per_torch:?}");
    assert!(per_torch.iter().filter(|&&n| n > 100).count() >= 3, "{per_torch:?}");
    assert!(most_in_window(&want) >= 8, "{}", most_in_window(&want));
    for drain_every in [1, 7, 1500] {
        assert_eq!(logged(w.clone(), levers, &stim, drain_every), want, "drain every {drain_every}");
    }
}

#[test]
fn log_equals_the_interpreted_engine_with_burnout() {
    // With in-world burnout a torch at the limit stays off: fewer turn-offs, the same on both.
    let stim = stimulus(1500);
    let (w, levers, torches) = circuit(Parity::VANILLA);
    let want = interpreted(w.clone(), levers, &torches, &stim);
    let (legacy, ..) = circuit(Parity::LEGACY);
    assert!(want.len() < interpreted(legacy, levers, &torches, &stim).len(), "no torch burnt out");
    assert_eq!(most_in_window(&want), 8);
    assert_eq!(logged(w, levers, &stim, 16), want);
}

/// The scheduled ticks redpiler runs in a redstone tick (`Compiler::scheduled_ticks_run`) are
/// the tick entries the interpreted engine has due in it (vanilla runs at most 65,536 a game
/// tick; a caller that builds for vanilla counts them).
#[test]
fn scheduled_tick_count_equals_the_interpreted_engine() {
    for parity in [Parity::LEGACY, Parity::VANILLA] {
        let stim = stimulus(1500);
        let (mut w, levers, _) = circuit(parity);
        let mut r = BackendRunner::new(w.clone(), DIRECT);
        let (mut want, mut got) = (Vec::new(), Vec::new());
        let mut seen = r.scheduled_ticks_run();
        assert_eq!(seen, 0);
        for flips in &stim {
            for (lever, flip) in levers.iter().zip(flips) {
                if *flip {
                    mchprs_redstone::on_use(w.get_block(*lever), &mut w, *lever);
                    r.use_block(*lever);
                }
            }
            want.push(w.to_be_ticked.iter().filter(|e| e.ticks_left <= 1).count() as u64);
            mchprs_redstone::tick_world(&mut w);
            r.tick();
            let now = r.scheduled_ticks_run();
            got.push(now - seen);
            seen = now;
        }
        let total: u64 = want.iter().sum();
        assert!(total > 1000 && want.iter().any(|&n| n >= 3), "{total} ticks");
        assert_eq!(got, want);
    }
}

/// Leaving redpiler hands the pending ticks back in the order they were scheduled, a burnt-out
/// torch's re-light check (80 rt ahead) before the ticks scheduled after it for the same redstone
/// tick: the interpreted engine carries on exactly as if it had run from the start.
#[test]
fn leaving_redpiler_keeps_the_order_of_a_re_light_check() {
    let stim = stimulus(1500);
    let (start, levers, _) = circuit(Parity::VANILLA);
    // the interpreted run: its state after every tick, and the ticks where a re-light check is
    // due soon together with another tick of its priority
    let mut w = start.clone();
    let (mut want, mut cuts) = (Vec::new(), Vec::new());
    let mut burnt: Vec<BlockPos> = Vec::new();
    for (t, flips) in stim.iter().enumerate() {
        burnt.retain(|p| w.to_be_ticked.iter().any(|e| e.pos == *p));
        burnt.extend(w.to_be_ticked.iter().filter(|e| e.ticks_left > 16).map(|e| e.pos));
        let tied = |p: &BlockPos| {
            let c = w.to_be_ticked.iter().find(|e| e.pos == *p).unwrap();
            let same = |e: &&mchprs_world::TickEntry| {
                e.pos != c.pos && (e.ticks_left, e.tick_priority) == (c.ticks_left, c.tick_priority)
            };
            c.ticks_left < 16 && w.to_be_ticked.iter().any(|e| same(&e))
        };
        if burnt.iter().any(tied) {
            cuts.push(t);
        }
        for (lever, flip) in levers.iter().zip(flips) {
            if *flip {
                mchprs_redstone::on_use(w.get_block(*lever), &mut w, *lever);
            }
        }
        mchprs_redstone::tick_world(&mut w);
        want.push(snapshot(&w, false));
    }
    assert!(cuts.len() >= 5, "no re-light check is due together with another tick: {cuts:?}");
    for &cut in cuts.iter().take(24) {
        let mut r = BackendRunner::new(start.clone(), DIRECT);
        for (t, flips) in stim.iter().enumerate().take(cut + 40) {
            if t == cut {
                r.reset_to_interpreted();
            }
            for (lever, flip) in levers.iter().zip(flips) {
                if *flip {
                    r.use_block(*lever);
                }
            }
            r.tick();
            assert!(snapshot(r.world(), false) == want[t], "left redpiler at tick {cut}, differs after tick {t}");
        }
    }
}

#[test]
fn log_does_not_change_the_run() {
    let stim = stimulus(400);
    let (w, levers, _) = circuit(Parity::LEGACY);
    let run = |log: bool| {
        let mut r = BackendRunner::new(w.clone(), DIRECT);
        assert_eq!(r.log_torch_offs(log), log);
        let mut trace = Vec::new();
        for flips in &stim {
            for (lever, flip) in levers.iter().zip(flips) {
                if *flip {
                    r.use_block(*lever);
                }
            }
            r.tick();
            trace.push(snapshot(r.world(), false));
        }
        trace
    };
    assert!(run(true) == run(false));
}

#[test]
fn log_is_off_until_asked_for_and_after_a_reset() {
    let stim = stimulus(200);
    let (w, levers, _) = circuit(Parity::LEGACY);
    let mut r = BackendRunner::new(w, DIRECT);
    let drive = |r: &mut BackendRunner| {
        for flips in &stim {
            for (lever, flip) in levers.iter().zip(flips) {
                if *flip {
                    r.use_block(*lever);
                }
            }
            r.tick();
        }
    };
    drive(&mut r);
    assert!(r.drain_torch_offs().is_empty(), "off by default");
    assert!(r.log_torch_offs(true));
    drive(&mut r);
    let n = r.drain_torch_offs();
    assert!(!n.is_empty());
    // ticks count from the compile, not from the moment the log was turned on
    assert!(n.iter().all(|&(_, t)| (200..400).contains(&t)), "{n:?}");
    drive(&mut r);
    assert!(!r.log_torch_offs(false), "turning it off drops what it holds");
    assert!(r.drain_torch_offs().is_empty());
    assert!(r.log_torch_offs(true));
    assert!(r.drain_torch_offs().is_empty(), "turning it on starts empty");
    drive(&mut r);
    r.reset_to_interpreted();
    assert!(!r.is_redpiler());
}

#[test]
fn log_refuses_what_it_cannot_report_exactly() {
    // optimized: torches are folded into constants and merged
    let (w, ..) = circuit(Parity::LEGACY);
    let mut r = BackendRunner::new(w.clone(), DIRECT_OPT);
    assert!(!r.log_torch_offs(true));
    r.tickn(5);
    assert!(r.drain_torch_offs().is_empty());
    // a region with a piston: pistons move and break torches
    let mut w = w;
    w.set_block(
        pos(12, 1, 12),
        Block::Piston {
            extended: false,
            facing: BlockFacing::East,
        },
    );
    w.set_block(pos(10, 1, 12), Block::Sandstone {});
    w.set_block(
        pos(11, 1, 12),
        Block::Lever {
            face: LeverFace::Wall,
            facing: BlockDirection::East,
            powered: false,
        },
    );
    settle(&mut w, 50);
    let max = pos(w.x_size * 16 - 1, w.y_size * 16 - 1, w.z_size * 16 - 1);
    assert_eq!(mchprs_redpiler::check_supported(&w, (pos(0, 0, 0), max)), Ok(()));
    let mut r = BackendRunner::new(w, DIRECT);
    assert!(!r.log_torch_offs(true));
    // the interpreted engine has no log
    let (w, ..) = circuit(Parity::LEGACY);
    let mut r = BackendRunner::new(w, TestBackend::Redstone);
    assert!(!r.log_torch_offs(true));
}
