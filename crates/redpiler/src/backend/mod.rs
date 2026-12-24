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
    /// Turns the log of torch turn-offs on or off; either way the log starts empty. Returns
    /// whether the log is on. A backend returns `false` when it cannot report every torch of
    /// the region with its position: the caller must then measure on the interpreted engine.
    /// The log only records; the engine's behaviour is the same with and without it.
    fn log_torch_offs(&mut self, _on: bool) -> bool {
        false
    }
    /// Moves the logged torch turn-offs to `out`, oldest first: the torch's position and the
    /// tick it turned off in, counted from the compile (the first `tick` is 0).
    fn drain_torch_offs(&mut self, _out: &mut Vec<(BlockPos, u64)>) {}
    /// Scheduled ticks run since the compile, in node ticks (0: the backend does not count).
    fn scheduled_ticks_run(&self) -> u64 {
        0
    }
    /// Bytes allocated, by structure.
    fn memory(&self) -> Vec<(&'static str, usize)> {
        Vec::new()
    }
    /// Inspect block for debugging
    fn inspect(&mut self, pos: BlockPos);
}

use direct::DirectBackend;

#[enum_dispatch(JITBackend)]
pub enum BackendDispatcher {
    DirectBackend,
}
