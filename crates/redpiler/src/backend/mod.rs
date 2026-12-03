pub mod direct;

use std::sync::Arc;

use super::compile_graph::CompileGraph;
use super::task_monitor::TaskMonitor;
use super::CompilerOptions;
use crate::pistons::PistonPlan;
use enum_dispatch::enum_dispatch;
use mchprs_blocks::BlockPos;
use mchprs_world::{Parity, TickEntry, World};

#[enum_dispatch]
pub trait JITBackend {
    fn compile(
        &mut self,
        graph: CompileGraph,
        ticks: Vec<TickEntry>,
        options: &CompilerOptions,
        monitor: Arc<TaskMonitor>,
    );
    fn tick(&mut self);

    fn tickn(&mut self, ticks: u64) {
        for _ in 0..ticks {
            self.tick();
        }
    }

    fn on_use_block(&mut self, pos: BlockPos);
    fn set_pressure_plate(&mut self, pos: BlockPos, powered: bool);
    fn flush<W: World>(&mut self, world: &mut W, io_only: bool);
    fn reset<W: World>(&mut self, world: &mut W, io_only: bool);
    /// Engine state taken from the world after `compile`: parity flags, the world clock and
    /// the torch burnout history.
    fn set_world_state(
        &mut self,
        _parity: Parity,
        _clock: Option<u64>,
        _torch_toggles: &[(BlockPos, u64)],
    ) {
    }
    /// The pistons of the compiled region (after `compile` and `set_world_state`). The
    /// backend runs them with the interpreted piston code on its own copy of the blocks.
    fn load_pistons<W: World>(
        &mut self,
        _world: &W,
        _bounds: (BlockPos, BlockPos),
        _plan: PistonPlan,
    ) {
        unimplemented!("this backend cannot run pistons")
    }
    fn has_pending_ticks(&self) -> bool;
    /// Inspect block for debugging
    fn inspect(&mut self, pos: BlockPos);
}

use direct::DirectBackend;

#[enum_dispatch(JITBackend)]
pub enum BackendDispatcher {
    DirectBackend,
}
