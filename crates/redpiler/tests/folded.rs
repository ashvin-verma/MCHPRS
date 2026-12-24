//! `mchprs_redpiler::folded` against the direct backend without optimizations, which holds
//! every dust block as a node: after every tick the same state in every component, the same
//! level in every dust block, the same torch turn-offs and the same number of scheduled ticks.
//! The worlds are random, so they glitch, race, oscillate and lock repeaters far more than a
//! built one does.

#[allow(dead_code)]
#[path = "../../../tests/common/mod.rs"]
mod common;
use common::*;

use mchprs_blocks::blocks::{
    Block, Comparator, ComparatorMode, LeverFace, RedstoneWire, Repeater,
};
use mchprs_blocks::{BlockDirection, BlockFacing, BlockPos};
use mchprs_redpiler::folded::{FoldedSim, Options};
use mchprs_redpiler::{Compiler, CompilerOptions};
use mchprs_world::sparse::SparseWorld;
use mchprs_world::testing::TestWorld;
use mchprs_world::{Parity, SectionWorld, World};
use std::collections::HashMap;

fn threads(threads: usize) -> Options {
    Options {
        threads,
        ..Default::default()
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 20) % n as u64) as u32
    }
    fn direction(&mut self) -> BlockDirection {
        use BlockDirection::*;
        [North, South, East, West][self.below(4) as usize]
    }
}

fn bounds(w: &TestWorld) -> (BlockPos, BlockPos) {
    (
        pos(0, 0, 0),
        pos(w.x_size * 16 - 1, w.y_size * 16 - 1, w.z_size * 16 - 1),
    )
}

fn all_blocks(w: &TestWorld) -> Vec<(BlockPos, Block)> {
    let mut v = Vec::new();
    mchprs_world::for_each_block_optimized(w, bounds(w).0, bounds(w).1, |p| {
        let block = w.get_block(p);
        if block != Block::Air {
            v.push((p, block));
        }
    });
    v
}

/// A box of random redstone across chunk and section borders, run on the interpreted engine
/// for a while so that its states agree with each other.
fn random_world(rng: &mut Rng, parity: Parity) -> TestWorld {
    let mut w = TestWorld::new(3, 2, 3);
    w.redstone.parity = parity;
    let dust = 20 + rng.below(35);
    let (x0, z0) = (10 + rng.below(4) as i32, 9 + rng.below(4) as i32);
    let floors = 1 + rng.below(4) as i32;
    for floor in 0..floors {
        // two blocks apart, so that dust climbs and torches on one floor power the next
        let y = 13 + 2 * floor;
        for x in x0..x0 + 22 {
            for z in z0..z0 + 22 {
                if w.get_block(pos(x, y - 1, z)) == Block::Air && rng.below(100) < 92 {
                    w.set_block(pos(x, y - 1, z), Block::Sandstone {});
                }
                let facing = rng.direction();
                let block = match rng.below(100) {
                    n if n < dust => Block::RedstoneWire(RedstoneWire::default()),
                    n if n < dust + 13 => Block::Repeater(Repeater {
                        delay: 1 + rng.below(4) as u8,
                        facing,
                        ..Default::default()
                    }),
                    n if n < dust + 19 => Block::Comparator(Comparator {
                        facing,
                        mode: if rng.below(2) == 0 {
                            ComparatorMode::Compare
                        } else {
                            ComparatorMode::Subtract
                        },
                        powered: false,
                    }),
                    n if n < dust + 25 => Block::RedstoneTorch { lit: true },
                    n if n < dust + 29 => {
                        w.set_block(
                            pos(x, y, z).offset(facing.opposite().block_face()),
                            Block::Sandstone {},
                        );
                        Block::RedstoneWallTorch { lit: true, facing }
                    }
                    n if n < dust + 31 => Block::RedstoneLamp { lit: false },
                    n if n < dust + 35 => Block::Lever {
                        face: LeverFace::Floor,
                        facing,
                        powered: false,
                    },
                    n if n < dust + 36 => match rng.below(5) {
                        0 => Block::RedstoneBlock,
                        1 => trapdoor(),
                        2 => Block::Composter {
                            level: rng.below(9) as u8,
                        },
                        3 => Block::StoneButton {
                            face: LeverFace::Floor,
                            facing,
                            powered: false,
                        },
                        _ => Block::Glass {},
                    },
                    n if n < dust + 41 => Block::Sandstone {},
                    _ => continue,
                };
                w.set_block(pos(x, y, z), block);
            }
        }
    }
    for (p, block) in all_blocks(&w) {
        if matches!(block, Block::RedstoneWire(_)) {
            let wire = mchprs_redstone::wire::get_state_for_placement(&w, p);
            w.set_block(p, Block::RedstoneWire(wire));
        }
    }
    settle(&mut w, 60);
    w
}

/// The same blocks in a [`SparseWorld`].
fn sparse(w: &TestWorld) -> SparseWorld {
    let mut palette = vec![0];
    let mut index = HashMap::new();
    index.insert(0, 0u16);
    let (_, height, _) = w.size_in_sections();
    let mut layers = Vec::new();
    for chunk in &w.chunks {
        for y in 0..height * 16 {
            let mut cells = [0u16; 256];
            for (i, cell) in cells.iter_mut().enumerate() {
                let id = chunk.get_block(i as u32 & 15, y as u32, i as u32 >> 4);
                *cell = *index.entry(id).or_insert_with(|| {
                    palette.push(id);
                    palette.len() as u16 - 1
                });
            }
            layers.push((chunk.x, y, chunk.z, cells));
        }
    }
    let mut s = SparseWorld::new(w.x_size, w.y_size, w.z_size, palette);
    s.redstone.parity = w.redstone.parity;
    for (cx, y, cz, cells) in &layers {
        s.set_layer(*cx, *y, *cz, cells);
    }
    for (p, _) in all_blocks(w) {
        if let Some(entity) = w.get_block_entity(p) {
            s.set_block_entity(p, entity.clone());
        }
    }
    s
}

fn on(block: Block) -> Option<bool> {
    Some(match block {
        Block::Comparator(c) => c.powered,
        Block::RedstoneTorch { lit } | Block::RedstoneWallTorch { lit, .. } => lit,
        Block::Repeater(r) => r.powered,
        Block::Lever { powered, .. }
        | Block::StoneButton { powered, .. }
        | Block::IronTrapdoor { powered, .. } => powered,
        Block::RedstoneLamp { lit } => lit,
        _ => return None,
    })
}

/// Every block of `w` as the folded engine has it.
fn assert_same(sim: &FoldedSim, w: &TestWorld, blocks: &[BlockPos], what: &str) {
    for &p in blocks {
        let block = w.get_block(p);
        let state = sim.state(p);
        if let Block::RedstoneWire(wire) = block {
            assert_eq!(state.map(|s| s.strength), Some(wire.power), "{what}: dust at {p}");
        } else if let Some(powered) = on(block) {
            let state = state.unwrap_or_else(|| panic!("{what}: no node at {p}"));
            assert_eq!(state.powered, powered, "{what}: {block:?} at {p}");
            if let Block::Repeater(r) = block {
                assert_eq!(state.locked, r.locked, "{what}: {block:?} at {p}");
            }
        }
    }
}

#[derive(Default)]
struct Seen {
    /// ticks scheduled when the engines started, and when they handed the world back
    at_start: usize,
    at_end: usize,
    turn_offs: usize,
    ticks: u64,
    locked: usize,
}

fn compare(seed: u64, parity: Parity) -> Seen {
    let mut rng = Rng(seed);
    let mut w = random_world(&mut rng, parity);
    let blocks: Vec<BlockPos> = all_blocks(&w).into_iter().map(|b| b.0).collect();
    let levers: Vec<BlockPos> = blocks
        .iter()
        .copied()
        .filter(|&p| matches!(w.get_block(p), Block::Lever { .. } | Block::StoneButton { .. }))
        .collect();

    let mut seen = Seen::default();
    let sparse = sparse(&w);
    let mut sim = if seed % 2 == 0 {
        FoldedSim::compile(&w, &w.to_be_ticked, threads(1)).unwrap()
    } else {
        FoldedSim::compile(&sparse, &w.to_be_ticked, threads(3)).unwrap()
    };
    // half of the dust in one pass over the world, the rest one by one
    sim.watch_dust(&w, 2, |p| (p.x + p.z) % 2 == 0).unwrap();
    sim.watch(&w, blocks.iter().copied());
    sim.log_torch_offs(true);
    let mut direct = Compiler::default();
    // from here on the scheduled ticks are the engines', not the world's
    let ticks = std::mem::take(&mut w.to_be_ticked);
    seen.at_start = ticks.len();
    direct.compile(&w, bounds(&w), CompilerOptions::default(), ticks, Default::default());
    assert!(direct.log_torch_offs(true));
    if sim.stale_components() == 0 {
        assert_same(&sim, &w, &blocks, "at the start");
    }

    let (mut a, mut b) = (Vec::new(), Vec::new());
    for t in 0..200 {
        for &lever in &levers {
            // some levers rest, some flicker
            if rng.below(if lever.x % 2 == 0 { 3 } else { 24 }) == 0 {
                sim.on_use_block(lever);
                direct.on_use_block(lever);
            }
        }
        let ran = sim.tick();
        direct.tick();
        let what = format!("seed {seed}, tick {t}");
        seen.ticks += ran;
        assert_eq!(seen.ticks, direct.scheduled_ticks_run(), "{what}: scheduled ticks");
        a.clear();
        b.clear();
        sim.drain_torch_offs(&mut a);
        direct.drain_torch_offs(&mut b);
        assert_eq!(a, b, "{what}: torch turn-offs");
        seen.turn_offs += a.len();
        assert_eq!(sim.has_pending_ticks(), direct.has_pending_ticks(), "{what}");
        direct.flush(&mut w);
        assert_same(&sim, &w, &blocks, &what);
    }
    seen.locked = blocks.iter().filter(|&&p| matches!(w.get_block(p), Block::Repeater(r) if r.locked)).count();

    // both give the world back in the same state
    assert!(w.to_be_ticked.is_empty());
    let mut handed = w.clone();
    sim.write_back(&mut handed);
    let snapshot = sim.snapshot(&sparse, 2).unwrap();
    direct.reset(&mut w, bounds(&handed));
    for &p in &blocks {
        assert_eq!(handed.get_block(p), w.get_block(p), "seed {seed}: handed back at {p}");
        let entity = |w: &TestWorld| format!("{:?}", w.get_block_entity(p));
        assert_eq!(entity(&handed), entity(&w), "seed {seed}: at {p}");
        assert_eq!(snapshot.get_block(p), w.get_block(p), "seed {seed}: snapshot at {p}");
        let entity = format!("{:?}", snapshot.get_block_entity(p));
        assert_eq!(entity, format!("{:?}", w.get_block_entity(p)), "seed {seed}: at {p}");
    }
    let key = |e: &mchprs_world::TickEntry| (e.ticks_left, e.tick_priority, e.pos.x, e.pos.y, e.pos.z);
    let (mut a, mut b) = (handed.to_be_ticked, w.to_be_ticked);
    a.sort_by_key(key);
    b.sort_by_key(key);
    assert_eq!(a, b, "seed {seed}: scheduled ticks handed back");
    seen.at_end = a.len();
    seen
}

#[test]
fn random_worlds_equal_the_direct_backend() {
    let (mut turn_offs, mut ticks, mut locked, mut at_start, mut at_end) = (0, 0, 0, 0, 0);
    for seed in 1..=150u64 {
        let parity = Parity {
            torch_burnout: false,
            no_stacked_dust: seed % 3 == 0,
        };
        let seen = compare(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | seed & 1, parity);
        turn_offs += seen.turn_offs;
        ticks += seen.ticks;
        locked += seen.locked;
        at_start += seen.at_start;
        at_end += seen.at_end;
    }
    println!(
        "{turn_offs} turn-offs, {ticks} scheduled ticks, {locked} repeaters locked at the end, \
         {at_start} ticks taken over and {at_end} handed back"
    );
    assert!(
        turn_offs > 5_000 && ticks > 100_000 && locked > 50 && at_start > 50 && at_end > 50,
        "the worlds do too little"
    );
}

/// What the engine cannot run it refuses, with the place.
#[test]
fn refuses_what_it_cannot_run() {
    let mut w = TestWorld::new(1, 1, 1);
    make_lever(&mut w, pos(1, 2, 1));
    make_wire(&mut w, pos(2, 2, 1));
    assert!(FoldedSim::compile(&w, &[], threads(0)).is_ok());
    let mut observer = w.clone();
    observer.set_block(
        pos(3, 2, 1),
        Block::Observer {
            facing: BlockFacing::West,
            powered: false,
        },
    );
    let refused = FoldedSim::compile(&observer, &[], threads(0)).err().unwrap();
    assert_eq!(refused.pos, Some(pos(3, 2, 1)));
    w.redstone.parity = Parity::VANILLA;
    assert!(FoldedSim::compile(&w, &[], threads(0)).is_err());
}
