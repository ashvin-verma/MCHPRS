use mchprs_blocks::blocks::{Block, Comparator, ComparatorMode, LeverFace, Repeater};
use mchprs_blocks::{BlockDirection, BlockPos};
use mchprs_redpiler::{BackendVariant, Compiler, CompilerOptions};
use mchprs_redstone::wire::make_cross;
use mchprs_world::testing::TestWorld;
use mchprs_world::World;

struct RedpilerInstance {
    options: CompilerOptions,
    compiler: Compiler,
}

impl RedpilerInstance {
    fn new(world: &TestWorld, variant: BackendVariant, optimize: bool) -> RedpilerInstance {
        let options = CompilerOptions {
            backend_variant: variant,
            optimize,
            ..Default::default()
        };
        let mut compiler = Compiler::default();
        let max_x = world.x_size * 16 - 1;
        let max_y = world.y_size * 16 - 1;
        let max_z = world.z_size * 16 - 1;
        let bounds = (BlockPos::new(0, 0, 0), BlockPos::new(max_x, max_y, max_z));
        let monitor = Default::default();
        let ticks = world.to_be_ticked.clone();
        compiler.compile(world, bounds, options.clone(), ticks, monitor);
        RedpilerInstance { options, compiler }
    }
}

#[derive(Copy, Clone)]
pub enum TestBackend {
    Redstone,
    Redpiler(BackendVariant),
    /// Redpiler with optimization passes (wires are folded into links).
    RedpilerOptimized(BackendVariant),
}

pub struct BackendRunner {
    world: TestWorld,
    redpiler: Option<RedpilerInstance>,
}

impl BackendRunner {
    pub fn new(world: TestWorld, backend: TestBackend) -> BackendRunner {
        match backend {
            TestBackend::Redstone => BackendRunner {
                world,
                redpiler: None,
            },
            TestBackend::Redpiler(variant) => BackendRunner {
                redpiler: Some(RedpilerInstance::new(&world, variant, false)),
                world,
            },
            TestBackend::RedpilerOptimized(variant) => BackendRunner {
                redpiler: Some(RedpilerInstance::new(&world, variant, true)),
                world,
            },
        }
    }

    pub fn tick(&mut self) {
        if let Some(redpiler) = &mut self.redpiler {
            redpiler.compiler.tick();
            redpiler.compiler.flush(&mut self.world);
            return;
        }

        mchprs_redstone::tick_world(&mut self.world);
    }

    pub fn tickn(&mut self, n: usize) {
        for _ in 0..n {
            self.tick();
        }
    }

    /// Stops redpiler (writing its state back into the world) and continues on the
    /// interpreted engine.
    #[allow(dead_code)]
    pub fn reset_to_interpreted(&mut self) {
        if let Some(mut redpiler) = self.redpiler.take() {
            let max = BlockPos::new(
                self.world.x_size * 16 - 1,
                self.world.y_size * 16 - 1,
                self.world.z_size * 16 - 1,
            );
            redpiler.compiler.flush(&mut self.world);
            redpiler
                .compiler
                .reset(&mut self.world, (BlockPos::new(0, 0, 0), max));
        }
    }

    pub fn is_redpiler(&self) -> bool {
        self.redpiler.is_some()
    }

    /// `Compiler::log_torch_offs` (false on the interpreted engine).
    #[allow(dead_code)]
    pub fn log_torch_offs(&mut self, on: bool) -> bool {
        match &mut self.redpiler {
            Some(redpiler) => redpiler.compiler.log_torch_offs(on),
            None => false,
        }
    }

    /// `Compiler::scheduled_ticks_run` (0 on the interpreted engine).
    #[allow(dead_code)]
    pub fn scheduled_ticks_run(&mut self) -> u64 {
        match &mut self.redpiler {
            Some(redpiler) => redpiler.compiler.scheduled_ticks_run(),
            None => 0,
        }
    }

    /// `Compiler::drain_torch_offs` (nothing on the interpreted engine).
    #[allow(dead_code)]
    pub fn drain_torch_offs(&mut self) -> Vec<(BlockPos, u64)> {
        let mut out = Vec::new();
        if let Some(redpiler) = &mut self.redpiler {
            redpiler.compiler.drain_torch_offs(&mut out);
        }
        out
    }

    pub fn world(&self) -> &TestWorld {
        &self.world
    }

    pub fn block(&self, pos: BlockPos) -> Block {
        self.world.get_block(pos)
    }

    /// Powered/lit state of a component (panics for blocks without one).
    pub fn powered(&self, pos: BlockPos) -> bool {
        is_block_powered(self.world.get_block(pos))
            .unwrap_or_else(|| panic!("no powered state at {}: {:?}", pos, self.block(pos)))
    }

    /// Power level of the dust at `pos`.
    pub fn wire_power(&self, pos: BlockPos) -> u8 {
        match self.world.get_block(pos) {
            Block::RedstoneWire(wire) => wire.power,
            other => panic!("no wire at {}: {:?}", pos, other),
        }
    }

    /// `f(self)` before the first tick and after each of `n` ticks.
    pub fn trace<T>(&mut self, n: usize, mut f: impl FnMut(&Self) -> T) -> Vec<T> {
        let mut v = vec![f(self)];
        for _ in 0..n {
            self.tick();
            v.push(f(self));
        }
        v
    }

    pub fn use_block(&mut self, pos: BlockPos) {
        if let Some(redpiler) = &mut self.redpiler {
            redpiler.compiler.on_use_block(pos);
            redpiler.compiler.flush(&mut self.world);
            return;
        }
        mchprs_redstone::on_use(self.world.get_block(pos), &mut self.world, pos);
    }

    pub fn check_block_powered(&self, pos: BlockPos, powered: bool) {
        if let Some(redpiler) = &self.redpiler {
            assert_eq!(
                is_block_powered(self.world.get_block(pos)),
                Some(powered),
                "when testing on redpiler options: {:#?}",
                redpiler.options
            );
            return;
        }
        assert_eq!(
            is_block_powered(self.world.get_block(pos)),
            Some(powered),
            "when testing with the base redstone implementation"
        );
    }

    pub fn check_powered_for(&mut self, pos: BlockPos, powered: bool, ticks: usize) {
        for _ in 0..ticks {
            self.check_block_powered(pos, powered);
            self.tick();
        }
    }
}

fn is_block_powered(block: Block) -> Option<bool> {
    if let Some(powered) = block.clone().get_pressure_plate_powered() {
        return Some(*powered);
    }
    Some(match block {
        Block::Comparator(comparator) => comparator.powered,
        Block::RedstoneTorch { lit } => lit,
        Block::RedstoneWallTorch { lit, .. } => lit,
        Block::Repeater(repeater) => repeater.powered,
        Block::Lever { powered, .. } => powered,
        Block::StoneButton { powered, .. } => powered,
        Block::RedstoneLamp { lit } => lit,
        Block::IronTrapdoor { powered, .. } => powered,
        Block::NoteBlock { powered, .. } => powered,
        Block::Observer { powered, .. } => powered,
        _ => return None,
    })
}

#[allow(unused_macros)]
macro_rules! test_all_backends {
    ($name:ident) => {
        paste::paste! {
            #[test]
            fn [< $name _redstone >]() { $name(TestBackend::Redstone) }
            #[test]
            fn [< $name _rp_direct >]() { $name(TestBackend::Redpiler(::mchprs_redpiler::BackendVariant::Direct)) }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use test_all_backends;

/// Like `test_all_backends`, plus redpiler with optimizations.
#[allow(unused_macros)]
macro_rules! test_all_backends_opt {
    ($name:ident) => {
        paste::paste! {
            #[test]
            fn [< $name _redstone >]() { $name(TestBackend::Redstone) }
            #[test]
            fn [< $name _rp_direct >]() { $name(TestBackend::Redpiler(::mchprs_redpiler::BackendVariant::Direct)) }
            #[test]
            fn [< $name _rp_direct_opt >]() { $name(TestBackend::RedpilerOptimized(::mchprs_redpiler::BackendVariant::Direct)) }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use test_all_backends_opt;

/// Updates every non-air block in the world, then runs the interpreted engine until nothing
/// is scheduled (at most `max` ticks). Use it before handing a hand-built world to a runner:
/// redpiler compiles the world's current state and does not settle it.
#[allow(dead_code)]
pub fn settle(world: &mut TestWorld, max: usize) {
    let max_pos = BlockPos::new(
        world.x_size * 16 - 1,
        world.y_size * 16 - 1,
        world.z_size * 16 - 1,
    );
    let mut positions = Vec::new();
    mchprs_world::for_each_block_optimized(world, BlockPos::new(0, 0, 0), max_pos, |pos| {
        positions.push(pos)
    });
    for pos in positions {
        let block = world.get_block(pos);
        if !matches!(block, Block::Air) {
            mchprs_redstone::update(block, world, pos);
        }
    }
    for _ in 0..max {
        if world.to_be_ticked.is_empty()
            && world.redstone.block_events.is_empty()
            && world.redstone.moving_blocks.is_empty()
        {
            return;
        }
        mchprs_redstone::tick_world(world);
    }
}

/// Helper function to create a BlockPos
pub fn pos(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

/// Place a block with a block of sandstone below it
pub fn place_on_block(world: &mut TestWorld, block_pos: BlockPos, block: Block) {
    world.set_block(block_pos - pos(0, 1, 0), Block::Sandstone {});
    world.set_block(block_pos, block);
}

pub fn trapdoor() -> Block {
    Block::IronTrapdoor {
        facing: Default::default(),
        half: Default::default(),
        powered: false,
        open: false,
        waterlogged: false,
    }
}

/// Creates a lever at `lever_pos` with a block of sandstone below it
pub fn make_lever(world: &mut TestWorld, lever_pos: BlockPos) {
    place_on_block(
        world,
        lever_pos,
        Block::Lever {
            face: LeverFace::Floor,
            facing: BlockDirection::West,
            powered: false,
        },
    );
}

/// Creates a repeater at `repeater_pos` with a block of sandstone below it
pub fn make_repeater(
    world: &mut TestWorld,
    repeater_pos: BlockPos,
    delay: u8,
    direction: BlockDirection,
) {
    place_on_block(
        world,
        repeater_pos,
        Block::Repeater(Repeater {
            delay,
            facing: direction,
            ..Default::default()
        }),
    );
}

/// Creates a wire at `wire_pos` with a block of sandstone below it
pub fn make_wire(world: &mut TestWorld, wire_pos: BlockPos) {
    place_on_block(world, wire_pos, Block::RedstoneWire(make_cross(0)));
}

/// Creates a comparator at `comp_pos` with a block of sandstone below it
pub fn make_comparator(
    world: &mut TestWorld,
    comp_pos: BlockPos,
    mode: ComparatorMode,
    facing: BlockDirection,
) {
    place_on_block(
        world,
        comp_pos,
        Block::Comparator(Comparator {
            mode,
            facing,
            ..Default::default()
        }),
    );
}

/// Every block of the world (wire power left out when `skip_wire_power`), for comparisons.
#[allow(dead_code)]
pub fn snapshot(world: &TestWorld, skip_wire_power: bool) -> Vec<(BlockPos, Block)> {
    let mut v = Vec::new();
    for x in 0..world.x_size * 16 {
        for y in 0..world.y_size * 16 {
            for z in 0..world.z_size * 16 {
                let p = BlockPos::new(x, y, z);
                let mut b = world.get_block(p);
                if matches!(b, Block::Air) {
                    continue;
                }
                if skip_wire_power && let Block::RedstoneWire(w) = &mut b {
                    w.power = 0;
                }
                v.push((p, b));
            }
        }
    }
    v
}

/// Runs `world` on the interpreted engine and on `backend` side by side for `ticks` redstone
/// ticks, using the blocks in `inputs` (a lever flip or button press at `pos` just before
/// tick `t`), and asserts that every block is the same after every tick. Returns the number
/// of ticks in which some block changed (to check that the test does something).
#[allow(dead_code)]
pub fn assert_same_as_interpreted(
    world: &TestWorld,
    backend: TestBackend,
    ticks: usize,
    inputs: &[(usize, BlockPos)],
) -> usize {
    let skip_wire = matches!(backend, TestBackend::RedpilerOptimized(_));
    let mut reference = BackendRunner::new(world.clone(), TestBackend::Redstone);
    let mut subject = BackendRunner::new(world.clone(), backend);
    let mut last = snapshot(reference.world(), skip_wire);
    let mut changes = 0;
    for t in 0..ticks {
        for &(at, pos) in inputs {
            if at == t {
                reference.use_block(pos);
                subject.use_block(pos);
            }
        }
        reference.tick();
        subject.tick();
        let want = snapshot(reference.world(), skip_wire);
        let got = snapshot(subject.world(), skip_wire);
        if want != got {
            let diff: Vec<_> = want
                .iter()
                .filter(|e| !got.contains(e))
                .map(|(p, b)| (*p, *b, subject.block(*p)))
                .chain(
                    got.iter()
                        .filter(|e| !want.iter().any(|(p, _)| p == &e.0))
                        .map(|(p, b)| (*p, Block::Air, *b)),
                )
                .collect();
            panic!(
                "tick {}: blocks differ (pos, interpreted, redpiler): {:?}",
                t + 1,
                diff
            );
        }
        if want != last {
            changes += 1;
        }
        last = want;
    }
    changes
}
