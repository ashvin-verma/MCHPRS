//! Speed of pistons on redpiler against the interpreted engine (PARITY.md, section 5).
//! Not run by default: `cargo test --release --test speed_pistons -- --ignored --nocapture`.
//! Self-contained, so it also runs on older commits for comparisons.

use mchprs_blocks::blocks::{Block, LeverFace, Repeater};
use mchprs_blocks::{BlockDirection, BlockFacing, BlockPos};
use mchprs_redpiler::{BackendVariant, Compiler, CompilerOptions};
use mchprs_world::testing::TestWorld;
use mchprs_world::World;
use std::time::Instant;

/// The world is `chunks()` x `chunks()` chunks (`BENCH_CHUNKS`, default 8).
fn chunks() -> i32 {
    std::env::var("BENCH_CHUNKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8)
}
const SPACING: i32 = 6;

fn on_block(w: &mut TestWorld, p: BlockPos, block: Block) {
    w.set_block(p - BlockPos::new(0, 1, 0), Block::Sandstone {});
    w.set_block(p, block);
}

fn lever(w: &mut TestWorld, p: BlockPos) {
    on_block(
        w,
        p,
        Block::Lever {
            face: LeverFace::Floor,
            facing: BlockDirection::West,
            powered: false,
        },
    );
}

fn repeater(w: &mut TestWorld, p: BlockPos, facing: BlockDirection) {
    on_block(
        w,
        p,
        Block::Repeater(Repeater {
            delay: 1,
            facing,
            ..Default::default()
        }),
    );
}

fn wire(w: &mut TestWorld, p: BlockPos) {
    on_block(
        w,
        p,
        Block::RedstoneWire(mchprs_redstone::wire::make_cross(0)),
    );
}

#[derive(Clone, Copy)]
enum Cell {
    /// An observer-piston clock (dynamic pistons): the piston moves a block in front of the
    /// observer that drives it.
    ObserverClock,
    /// A repeater ring clock driving a sticky piston (actuator pistons).
    RingPiston,
    /// The same ring clock driving a lamp (no pistons).
    RingLamp,
    /// Ring clocks with lamps, and an observer-piston clock in every 25th cell.
    Mixed,
}

/// Builds the cell at offset `o`; returns its start lever.
fn build(w: &mut TestWorld, cell: Cell, o: BlockPos) -> BlockPos {
    let p = |x, y, z| o + BlockPos::new(x, y, z);
    match cell {
        Cell::ObserverClock => {
            w.set_block(
                p(1, 1, 0),
                Block::StickyPiston {
                    extended: false,
                    facing: BlockFacing::East,
                },
            );
            w.set_block(
                p(2, 1, 1),
                Block::Observer {
                    facing: BlockFacing::North,
                    powered: false,
                },
            );
            wire(w, p(2, 1, 2));
            wire(w, p(1, 1, 2));
            repeater(w, p(1, 1, 1), BlockDirection::South);
            lever(w, p(0, 1, 2));
            w.set_block(p(2, 1, 0), Block::Stone {});
            p(0, 1, 2)
        }
        Cell::Mixed => unreachable!(),
        Cell::RingPiston | Cell::RingLamp => {
            repeater(w, p(1, 1, 0), BlockDirection::West);
            wire(w, p(2, 1, 0));
            repeater(w, p(2, 1, 1), BlockDirection::North);
            wire(w, p(2, 1, 2));
            repeater(w, p(1, 1, 2), BlockDirection::East);
            wire(w, p(0, 1, 2));
            wire(w, p(0, 1, 1));
            wire(w, p(0, 1, 0));
            wire(w, p(3, 1, 0));
            if matches!(cell, Cell::RingPiston) {
                w.set_block(
                    p(4, 1, 0),
                    Block::StickyPiston {
                        extended: false,
                        facing: BlockFacing::South,
                    },
                );
                w.set_block(p(4, 1, 1), Block::Stone {});
            } else {
                w.set_block(p(4, 1, 0), Block::RedstoneLamp { lit: false });
            }
            // The lever sits beside the dust at (0,1,1).
            w.set_block(p(-1, 0, 1), Block::Sandstone {});
            w.set_block(
                p(-1, 1, 1),
                Block::Lever {
                    face: LeverFace::Floor,
                    facing: BlockDirection::West,
                    powered: false,
                },
            );
            p(-1, 1, 1)
        }
    }
}

fn world(cell: Cell) -> (TestWorld, Vec<BlockPos>) {
    let mut w = TestWorld::new(chunks(), 1, chunks());
    let mut levers = Vec::new();
    let n = (chunks() * 16 - 2) / SPACING;
    for i in 0..n {
        for j in 0..n {
            let o = BlockPos::new(1 + i * SPACING, 0, 1 + j * SPACING);
            let cell = match cell {
                Cell::Mixed if i % 5 == 0 && j % 5 == 0 => Cell::ObserverClock,
                Cell::Mixed => Cell::RingLamp,
                c => c,
            };
            levers.push(build(&mut w, cell, o));
        }
    }
    // Settle, as a player's world would be.
    for _ in 0..100 {
        mchprs_redstone::tick_world(&mut w);
    }
    (w, levers)
}

fn bounds() -> (BlockPos, BlockPos) {
    (
        BlockPos::new(0, 0, 0),
        BlockPos::new(chunks() * 16 - 1, 15, chunks() * 16 - 1),
    )
}

/// Ticks per second on the interpreted engine and on redpiler (optimized if `optimize`),
/// after a 1-tick pulse on every start lever.
fn measure(cell: Cell, name: &str, interp_ticks: usize, rp_ticks: usize) {
    let (w, levers) = world(cell);
    let plan = mchprs_redpiler::pistons::analyze(&w, bounds()).expect("refused");
    eprintln!(
        "{name}: {} pistons, dynamic {}, {:?}",
        plan.sites.len(),
        plan.dynamic,
        mchprs_redpiler::pistons::why_not_actuators(&w, bounds())
    );

    let mut iw = w.clone();
    for &l in &levers {
        mchprs_redstone::on_use(iw.get_block(l), &mut iw, l);
    }
    mchprs_redstone::tick_world(&mut iw);
    for &l in &levers {
        mchprs_redstone::on_use(iw.get_block(l), &mut iw, l);
    }
    eprintln!("{name}: interpreted");
    let start = Instant::now();
    for _ in 0..interp_ticks {
        mchprs_redstone::tick_world(&mut iw);
    }
    let interp = interp_ticks as f64 / start.elapsed().as_secs_f64();
    let moved = (0..chunks() * 16)
        .flat_map(|x| (0..chunks() * 16).map(move |z| BlockPos::new(x, 1, z)))
        .filter(|&p| iw.get_block(p) != w.get_block(p))
        .count();
    assert!(moved > 0, "{name}: nothing runs");

    for optimize in [false, true] {
        let mut rw = w.clone();
        let mut compiler = Compiler::default();
        let options = CompilerOptions {
            backend_variant: BackendVariant::Direct,
            optimize,
            ..Default::default()
        };
        eprintln!("{name}: compile -O {optimize}");
        let start = Instant::now();
        compiler.compile(
            &rw,
            bounds(),
            options,
            rw.to_be_ticked.clone(),
            Default::default(),
        );
        let compile = start.elapsed().as_secs_f64();
        for &l in &levers {
            compiler.on_use_block(l);
        }
        compiler.tick();
        for &l in &levers {
            compiler.on_use_block(l);
        }
        eprintln!("{name}: run");
        let start = Instant::now();
        for _ in 0..rp_ticks {
            compiler.tick();
        }
        let rp = rp_ticks as f64 / start.elapsed().as_secs_f64();
        if std::env::var_os("BENCH_CHECK").is_some()
            && matches!(cell, Cell::ObserverClock | Cell::RingPiston)
        {
            // Same blocks as the interpreted engine after the same number of ticks (the
            // lamps of the ring clocks are left out: they differ already without pistons,
            // see PARITY.md).
            let mut a = w.clone();
            let mut b = w.clone();
            let mut c3 = Compiler::default();
            c3.compile(
                &b,
                bounds(),
                CompilerOptions {
                    backend_variant: BackendVariant::Direct,
                    optimize,
                    ..Default::default()
                },
                b.to_be_ticked.clone(),
                Default::default(),
            );
            for round in 0..2 {
                for &l in &levers {
                    mchprs_redstone::on_use(a.get_block(l), &mut a, l);
                    c3.on_use_block(l);
                }
                if round == 0 {
                    mchprs_redstone::tick_world(&mut a);
                    c3.tick();
                }
            }
            for t in 0..300 {
                mchprs_redstone::tick_world(&mut a);
                c3.tick();
                c3.flush(&mut b);
                let n = chunks() * 16;
                let diff = (0..n)
                    .flat_map(|x| (0..n).map(move |z| BlockPos::new(x, 1, z)))
                    .filter(|&p| {
                        a.get_block(p) != b.get_block(p)
                            && !matches!(a.get_block(p), Block::RedstoneWire(_))
                    })
                    .collect::<Vec<_>>();
                assert!(
                    diff.is_empty(),
                    "{name}: differs at tick {t}: {:?}",
                    diff.iter()
                        .take(3)
                        .map(|&p| (p, a.get_block(p), b.get_block(p)))
                        .collect::<Vec<_>>()
                );
            }
            eprintln!("{name}: same blocks for 300 ticks");
        }
        compiler.flush(&mut rw);
        println!(
            "{name:<14} cells {:>4}  interpreted {:>10.0} rt/s  redpiler{} {:>10.0} rt/s  ({:.1}x, compile {:.0} ms)",
            levers.len(),
            interp,
            if optimize { " -O" } else { "   " },
            rp,
            rp / interp,
            compile * 1000.0
        );
    }
}

#[test]
#[ignore]
fn speed_without_pistons() {
    measure(Cell::RingLamp, "no pistons", 2_000, 50_000);
}

#[test]
#[ignore]
fn speed_with_pistons() {
    measure(Cell::RingPiston, "ring+piston", 2_000, 50_000);
    measure(Cell::ObserverClock, "observer clk", 2_000, 20_000);
    measure(Cell::Mixed, "mixed", 2_000, 50_000);
}
