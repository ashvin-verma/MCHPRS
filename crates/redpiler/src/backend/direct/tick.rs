use super::node::NodeId;
use super::*;
use mchprs_redstone::{TORCH_MAX_TOGGLES, TORCH_RESTART_DELAY_RT};

impl DirectBackend {
    // Benchmarks show that `tick_node` getting inlined into `tick` causes worse perf.
    #[inline(never)]
    pub fn tick_node(&mut self, node_id: NodeId) {
        let node = &mut self.nodes[node_id];
        node.pending_tick = false;

        match node.ty {
            NodeType::Repeater { delay, .. } => {
                if node.locked {
                    return;
                }

                let should_be_powered = get_bool_input(node);
                if node.powered && !should_be_powered {
                    self.set_node(node_id, false, 0);
                } else if !node.powered {
                    if !should_be_powered {
                        schedule_tick(
                            &mut self.scheduler,
                            node_id,
                            node,
                            delay as usize,
                            TickPriority::Higher,
                        );
                    }
                    self.set_node(node_id, true, 15);
                }
            }
            NodeType::Torch => {
                let should_be_powered = !get_bool_input(node);
                if let Some(now) = self.clock {
                    self.torch_tick_burnout(node_id, should_be_powered, now);
                } else if node.powered != should_be_powered {
                    if !should_be_powered {
                        self.log_torch_off(node_id);
                    }
                    self.set_node(node_id, should_be_powered, bool_to_ss(should_be_powered));
                }
            }
            NodeType::Observer => {
                if node.powered {
                    self.set_node(node_id, false, 0);
                } else {
                    schedule_tick(&mut self.scheduler, node_id, node, 1, TickPriority::Normal);
                    self.set_node(node_id, true, 15);
                }
            }
            NodeType::Comparator {
                mode, far_input, ..
            } => {
                let (mut input_power, side_input_power) = get_all_input(node);
                if let Some(far_override) = far_input
                    && input_power < 15
                {
                    input_power = far_override.get();
                }
                let old_strength = node.output_power;
                let new_strength = calculate_comparator_output(mode, input_power, side_input_power);
                if new_strength != old_strength {
                    self.set_node(node_id, new_strength > 0, new_strength);
                } else if mode == ComparatorMode::Compare && node.tail_links != 0 {
                    // A comparing comparator updates its neighbours on every tick.
                    notify_node_tail(
                        &mut self.scheduler,
                        &mut self.piston_requests,
                        &mut self.nodes,
                        &self.forward_links,
                        node_id,
                        false,
                        true,
                    );
                }
            }
            NodeType::Lamp => {
                let should_be_lit = get_bool_input(node);
                if node.powered && !should_be_lit {
                    self.set_node(node_id, false, 0);
                }
            }
            NodeType::Button => {
                if node.powered {
                    self.set_node(node_id, false, 0);
                }
            }
            NodeType::Removed => self.tick_removed(node_id),
            _ => {} //unreachable!("Node {:?} should not be ticked!", node.ty),
        }
    }

    /// A lit torch turns off in this tick: goes to the turn-off log when it is on.
    #[inline(always)]
    fn log_torch_off(&mut self, node_id: NodeId) {
        if let Some(log) = &mut self.torch_offs {
            // `queues_this_tick` has counted the running tick already.
            log.push((node_id, self.scheduler.now - 1));
        }
    }

    /// Torch tick with burnout (`Parity::torch_burnout`).
    fn torch_tick_burnout(&mut self, node_id: NodeId, should_be_powered: bool, now: u64) {
        let toggles = self.torch_toggles.entry(node_id).or_default();
        toggles.retain(|t| now - *t <= TORCH_TOGGLE_WINDOW_RT);
        let recent = toggles.len();
        let lit = self.nodes[node_id].powered;
        if lit {
            if !should_be_powered {
                self.log_torch_off(node_id);
                self.set_node(node_id, false, 0);
                self.torch_toggles.get_mut(&node_id).unwrap().push(now);
                if recent + 1 >= TORCH_MAX_TOGGLES {
                    let node = &mut self.nodes[node_id];
                    schedule_tick(
                        &mut self.scheduler,
                        node_id,
                        node,
                        TORCH_RESTART_DELAY_RT as usize,
                        TickPriority::Normal,
                    );
                }
            }
        } else if should_be_powered && recent < TORCH_MAX_TOGGLES {
            self.set_node(node_id, true, 15);
        }
    }
}
