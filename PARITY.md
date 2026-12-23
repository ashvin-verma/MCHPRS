# Vanilla parity (agni-parity branch)

This branch of MCHPRS moves the redstone engines closer to vanilla Minecraft Java Edition
1.20.4, the version MCHPRS targets. Parity mode is meant to stand alone as a reference engine:
every behaviour is calibrated against documented vanilla mechanics, cited below, not against
a running game. It is maintained for
[agni-pnr](https://github.com/ashvin-verma/agni-pnr), which uses MCHPRS as its simulator.
MCHPRS itself is by the MCHPR contributors under the MIT licence (see `LICENSE`).

Each gap below gives the vanilla behaviour in our own words, its source, a priority, and its
status here. Sources are public documentation only: the Minecraft Wiki
(<https://minecraft.wiki>), well-known community references on redstone mechanics, and
MCHPRS's own docs. No game code was used.

**Status:** **done** = matches vanilla, apart from the listed deviations, in the interpreted
engine and in redpiler. **partial** = some of it is done. **refused** = redpiler stops with an
error instead of simulating it differently. **deferred** = not done.

## Parity mode

Some fixes change results that existing users depend on, so they sit behind a per-world flag,
`mchprs_world::Parity`:

| field             | `Parity::LEGACY` (default) | `Parity::VANILLA` |
|-------------------|----------------------------|-------------------|
| `torch_burnout`   | off                        | on                |
| `no_stacked_dust` | off (stacked dust conducts) | on               |

* **Server:** `vanilla_parity = true` in `Config.toml` turns on `Parity::VANILLA` for every plot.
* **Embedding code** (for example `TestWorld`) sets `world.redstone.parity`.

With the flag off, a world without pistons or observers behaves exactly as upstream: same
block states, same tick order.

The fixes that only remove crashes or add blocks upstream never handled (cauldrons, observers,
pistons) are always on, because no existing world depends on the old behaviour.

**Ticking.** The interpreted engine must be driven by `mchprs_redstone::tick_world`. It runs a
redstone tick as two game ticks, each with three phases (scheduled ticks, block events, moving
blocks), and keeps the clock that torch burnout needs. The server does this already. Code that
ran its own loop over `to_be_ticked` still works for every component except pistons and torch
burnout. Burnout panics with a message if there is no clock.

## Gaps

| # | gap | priority | status |
|---|-----|----------|--------|
| 1 | Empty cauldron panics a comparator | P0 | **done** |
| 2 | Water cauldron comparator override | P0 | **done** |
| 3 | Redstone torch burnout | P1 | **done** (parity mode) |
| 4 | Observers | P1 | **done** |
| 5 | Pistons and sticky pistons | P1 | **done** in the interpreted engine, game-tick exact; redpiler **done** for the direct backend (actuator and dynamic tiers), except pistons that can move pistons and note blocks next to moved blocks (**refused**) |
| 6 | Dust on dust conducts vertically | P1 | **done** (parity mode) |
| 7 | Update order and BUD behaviour | P2 | **partial** |
| 8 | Target block power | P2 | deferred |
| 9 | Droppers and dispensers | P3 | deferred |
| 10 | Hoppers moving items | P3 | deferred |
| 11 | Daylight detectors | P3 | deferred |
| 12 | Sculk sensors | P3 | deferred |
| 13 | Entities (items, minecarts, TNT, falling blocks) | P3 | deferred |
| 14 | Scheduled ticks per game tick are not limited | P3 | counted, not limited |

### 1. Empty cauldron panic (P0, done)

**Vanilla.** A comparator reading an empty cauldron outputs 0
([wiki: Cauldron](https://minecraft.wiki/w/Cauldron);
[wiki: Redstone Comparator, measuring block state](https://minecraft.wiki/w/Redstone_Comparator)).

**Upstream.** MCHPRS listed the empty cauldron as having a comparator reading, but had no value
for it and panicked (`unreachable!`), crashing the plot thread.

**Here.** It reads 0.

### 2. Water cauldron override (P0, done)

**Vanilla.** A comparator reads a water cauldron's fill level, 1 to 3 (same sources).

**Upstream.** A water cauldron read as an ordinary block.

**Here.** It reads the level. Redpiler gets this for free: it reads comparator overrides through
the same function when it compiles.

### 3. Redstone torch burnout (P1, done in parity mode)

**Vanilla.** A redstone torch that is turned off 8 times within 60 game ticks (30 rt) burns out:
it stays off and will not relight until those turn-offs have aged out of the window. A burnt-out
torch checks again by itself 160 game ticks (80 rt) later. While that check is pending, block
updates cannot schedule an earlier one (a block has at most one pending tick), so a torch whose
input keeps changing stays off for the full 80 rt and relights at the first chance after that.
Only turn-offs count.
([wiki: Redstone Torch, Burnout](https://minecraft.wiki/w/Redstone_Torch#Burnout))

**Here.**

* **Interpreted engine.** Turn-offs are kept with the redstone-tick clock
  (`RedstoneState.torch_toggles`). Behind `Parity::torch_burnout`.
* **Redpiler (direct backend).** Each torch node keeps its own turn-off times, and delays of 16
  or more go to an overflow queue in the scheduler. The history and the clock move between the
  world and the backend at compile and reset, so switching engines in the middle of a burnout
  keeps it. Optimisation passes keep torches as nodes, so burnout survives `-O`.
  A tick from the overflow queue runs before the ticks of the same priority that were scheduled
  later for the same redstone tick, as on the interpreted engine (ticks of one priority run in
  scheduling order). It used to run after them: a torch whose own tick fell on the re-light
  check of a burnt-out torch feeding it then lit for one tick on redpiler only
  (`tests/torch_offs.rs`, `log_equals_the_interpreted_engine_with_burnout`).
  A `reset` hands them back to the world in that order too
  (`leaving_redpiler_keeps_the_order_of_a_re_light_check`).

**Deviation.** Turn-offs are stamped in redstone ticks. They only differ from game-tick stamps
for torches driven at odd game ticks, which only pistons can cause.

**Counting without burning: the turn-off log.** A caller that wants to know whether a build
would burn torches in vanilla, without the torches burning here (legacy mode, or to see every
burnout rather than the first), can apply the rule itself to redpiler's log of turn-offs:

* `Compiler::log_torch_offs(true)` turns the log on for the compiled region and returns whether
  it is on. It is off by default, and a `reset` turns it off.
* `Compiler::drain_torch_offs(&mut out)` moves the logged turn-offs to `out`, oldest first:
  the torch's position and the tick it turned off in, counted from the compile (the first
  `tick` is 0).
* The log records what the interpreted engine shows as a lit torch going unlit in a tick, in
  both modes; it changes nothing about the run. One entry costs one push.
* It is exact only when every torch of the region is a node of its own. `log_torch_offs`
  returns `false`, and the caller has to count on the interpreted engine, after a compile with
  `optimize` (the passes can fold torches with constant inputs and merge duplicates) and for a
  region with pistons (they move and break torches).

`tests/torch_offs.rs` compares the log with the interpreted engine, torch by torch and tick by
tick, with and without burnout.

### 4. Observers (P1, done)

**Vanilla.** An observer watches the block in front of its face. When that block changes state,
the observer turns on 1 rt later for 1 rt, then off. While on it gives 15 strong and weak power
out of its back only, and it updates the block behind it and that block's neighbours. An
observer fires once when it is placed or moved by a piston. Changes it sees while it is on are
ignored, so an observer stuck on with nothing pending stays on.
([wiki: Observer](https://minecraft.wiki/w/Observer))

A comparator reads a signal source on its side through the power that source sends directly
into it. An observer facing away from the comparator's side counts; a lever or torch beside it
does not.
([wiki: Redstone Comparator](https://minecraft.wiki/w/Redstone_Comparator))

**Here.**

* **Interpreted engine.** Every block change the engine makes goes through
  `mchprs_redstone::set_block`, which tells observers watching that position.
* **Redpiler.** An observer is a node with an `Observe` edge from the node it watches. The
  direct backend notifies observers whenever a node's block state changes: `powered` or `lit`,
  a repeater's lock, a wire's power. Optimisation keeps observed wires as nodes.

**Deviations.**

* **Player edits.** Changes made by players, WorldEdit or `/setblock` do not notify observers.
* **Unmodelled state.** Only states MCHPRS models count: a wire changing shape without changing
  power, or a note block changing note, is invisible.

### 5. Pistons and sticky pistons (P1, done in the interpreted engine)

**Vanilla.** Sources: [wiki: Piston](https://minecraft.wiki/w/Piston),
[Sticky Piston](https://minecraft.wiki/w/Sticky_Piston),
[Quasi-connectivity](https://minecraft.wiki/w/Mechanics/Redstone/Quasi-connectivity),
[Block update](https://minecraft.wiki/w/Block_update),
[Tick](https://minecraft.wiki/w/Tick) (the phases of a game tick), and
[Zero-ticking](https://minecraft.wiki/w/Tutorials/Zero-ticking).

* **Power.** Any neighbour except the block in front of the face powers a piston. Through
  quasi-connectivity, anything that would power the block above it does too. A piston only
  checks its power when it gets a block update, which is what block update detectors (BUDs)
  exploit.
* **Actions.** Extending and retracting are block events. They run after the scheduled ticks of
  the game tick in which they were caused, and the piston checks its power again first.
* **Pushing.** A piston pushes up to 12 blocks. Fragile blocks (dust, torches, diodes, levers,
  buttons, plates, plants) are destroyed. Immovable blocks (obsidian, extended pistons, blocks
  with block entities such as containers, blocks at the world's height limits) stop it.
* **Travel.** Moved blocks are in motion for 2 game ticks and land in the following game tick.
  Blocks land after scheduled ticks and block events, so what landing causes (block events,
  scheduled ticks) can fall on odd game ticks.
* **Retracting.** A sticky piston pulls the block in front of its head unless it is air, fragile
  or immovable. If the piston loses power while the block it pushed is still moving, and either
  the move began in the same game tick or the loss of power comes from a scheduled tick (for
  example a 1 rt pulse from an observer or repeater), the extension is cut short. The block lands
  where it is and a sticky piston leaves it behind ("block dropping").

**Here.** The interpreted engine does all of the above. It runs each redstone tick as two game
ticks, each with three phases:

1. scheduled ticks;
2. block events;
3. moving blocks travel and land.

Work that a landing causes in an odd game tick stays on odd game ticks: ticks scheduled during
an odd game tick are due on an odd game tick. A world without pistons never has odd-phase work,
so it runs exactly as before.

Tests: `tests/parity.rs`, `piston_*`, `sticky_*`, `observer_pulse_makes_sticky_piston_drop_its_block`.

**Redpiler: actuator pistons.** Redpiler runs a piston when it can prove at compile time that
the piston's moves cannot affect any compiled node (`crates/redpiler/src/pistons.rs`):

1. **No quasi-connectivity or BUD dependence.** Nothing that can give power sits next to the
   block above the piston, and no solid block there has a power source beside it. The piston's
   power then comes from its direct neighbours only, and every change of those gives it a
   block update in the same phase of the same game tick, so it reacts to its power like a
   lamp. It must also start consistent: extended exactly when powered (or unable to move).
2. **Nothing the move touches is compiled.** The sweep is every position the piston can ever
   change: the head, the first run of up to 12 blocks in front of a retracted piston, the space
   beyond it, and the block a sticky piston pulls. No redstone component (anything redpiler
   compiles, dust, pistons, target blocks) is in the sweep or next to it, and no comparator
   reads a sweep position through a block.
3. **Nothing observes the move.** No observer faces the piston or a sweep position.

Pistons may not move other pistons, and two pistons' lines may not overlap.

An accepted actuator is an output node whose inputs are what powers it. The direct backend
keeps a copy of the chunks around the pistons and runs the interpreted piston code on it, in
step with the graph: each redstone tick is two game ticks of scheduled ticks, block events and
moving blocks, as in `tick_world`. A piston whose power changes gets its block update right
after the tick or update that changed it. Flushing writes the moved blocks into the world;
resetting also hands actions and moves under way, the clock, and the ticks due in odd game
ticks back to the world, so the interpreted engine carries on exactly. `-O` works: the piston
node is an output.

**Redpiler: dynamic pistons.** If any piston of the region breaks an actuator rule, every
piston runs in the dynamic tier instead (`crates/redpiler/src/backend/direct/pistons.rs`):
moves edit the graph at run time.

* **What can change.** Each piston's line is the run of blocks in front of it up to the
  first air or fragile block (which the push fills), at most 13 positions, cut at blocks no
  piston can move. A piston's own moves keep its blocks inside that range; another piston can
  put blocks into the gap and lengthen it, so the lines grow together to a fixed point. The
  union is the set of positions whose block can change.
* **Graph edits.** When a piston changes such a position, a node there is removed (its
  pending tick stays with the position, as in the interpreted engine, and goes to a node that
  lands there before it is due), a node is inserted for the new block if it is a component,
  and every node whose input search read the position (recorded at compile time, dust shapes
  included) searches again; its links are replaced at once.
* **Block updates.** Nodes react (`update_node`) when the piston code gives their position a
  block update, at the moment it does, as in the interpreted engine. A node whose power
  through dust changed also reacts, at the next update, because the dust's own updates would
  reach it. A component whose power changed without an update does not notice, as in the
  interpreted engine.
* **Quasi-connectivity and BUDs.** A piston's node has every input of the interpreted
  engine's power check, the block above included, but the piston only looks at it when it
  gets a block update: from the piston code, or through *update links* from the nodes whose
  state changes update the piston's position in the interpreted engine (levers and buttons
  update around themselves and their support, torches around themselves, diodes and
  observers the block in front and its neighbours, dust 2 blocks around, comparators in
  compare mode on every tick).
* **Odd game ticks.** The scheduler has a second set of queues for ticks due in odd game
  ticks; work scheduled during an odd game tick goes there.

The dynamic tier refuses pistons that another piston can move, note blocks next to positions
that can change (their sounds are events), and moves at the edge of the region. It compiles
without optimizations (`-O` falls back, with a warning), because it searches inputs block by
block at run time.

Tests (`tests/pistons.rs`) run each world side by side on the interpreted engine and on
redpiler (with and without `-O`) and compare every block after every redstone tick.
* Actuators: lever, repeater (delays 1 to 4), torch and dust driven pistons and sticky
  pistons, 1 rt observer pulses that make a sticky piston drop its block, a repeater-ring
  clock, the push limit, lever pulses of 1 rt and flips within one tick.
* Dynamic: pushing and pulling a redstone block into dust, a repeater and lamps; pushing
  stone into powered dust (destroying it) and a pushed block powered by a repeater; moving a
  block under a torch; a block-moving memory cell (set and reset, overlapping pulses); an
  observer-piston clock (sticky and not); quasi-connectivity from a lever and a BUD from a
  repeater into a block beside the block above; a piston chain whose second piston runs in
  odd game ticks; a redstone block crowded by a torch, dust, an observer, a repeater and a
  comparator; two pistons whose lines cross; 8 random input sequences of 400 ticks on each
  of these.
* Resets in the middle of moves, for both tiers; which tier a world gets; refusals.

**Speed** (`cargo test --release --test speed_pistons -- --ignored --nocapture`: 441 cells on
a 128x128 area, redstone ticks per second, direct backend, one machine, single runs):

| Cells | Interpreted | Redpiler | Redpiler `-O` |
|---|---|---|---|
| repeater-ring clocks with lamps (no pistons) | 73 | 50,800 | 99,000 |
| the same clocks, each driving a sticky piston that moves stone | 104 | 1,809 (17x) | 1,822 (dynamic: no `-O`) |
| observer-piston clocks (every cell moves a block every few ticks) | 248 | 807 (3.3x) | 808 |
| ring clocks with lamps, an observer-piston clock in every 25th cell | 77 | 14,268 (186x) | 13,718 |

Every piston here runs in the dynamic tier (each one has a component next to the blocks it
moves). A move costs a few microseconds: the piston code itself, plus an input search for
every node that reads a changed position (changes between blocks that look the same to the
search, such as air and a block in motion, are skipped). Worlds where pistons are a small part
of the circuit keep most of redpiler's speed; worlds made of moving pistons gain little.

Worlds without pistons run as before: on the first row, the commit before redpiler pistons
(`dc0d948`) gave 51,300 and 102,500 rt/s, this one 50,600 to 51,000 and 98,500 to 99,100
over three runs.

**Deferred.** Slime and honey blocks (not in MCHPRS's block list), item drops, entity pushing.

### 6. Dust on dust (P1, done in parity mode)

**Vanilla.** Dust powers neighbouring dust on the same level, and dust one level up or down
diagonally when no solid block cuts the connection. It never powers dust directly above or below
it.
([wiki: Redstone Dust](https://minecraft.wiki/w/Redstone_Dust))

**Upstream.** MCHPRS feeds dust from the dust directly above and below.

**Here.** With `Parity::no_stacked_dust` that path is skipped in both engines. Off by default
so that legacy layouts keep working.

**Known differences, unchanged from upstream:**

* the turbo wire path and the plain power calculation disagree on some up-diagonal cases;
* redpiler's distance for nested vertical dust differs from the interpreted engine.

### 7. Update order and BUD (P2, partial)

**Vanilla.** A block that updates all its neighbours does so in the order west, east, down, up,
north, south ([wiki: Block update](https://minecraft.wiki/w/Block_update)). Dust updates many
blocks around it in an order that depends on its location
([wiki: Redstone Dust](https://minecraft.wiki/w/Redstone_Dust); the README of the community mod
[Alternate Current](https://github.com/SpaceWalkerRS/alternate-current) describes vanilla
dust's update behaviour). BUDs rely on pistons checking power only when updated.

**Here.**

* Pistons check power only on update, so BUDs work: `piston_quasi_connectivity_and_bud`.
* New code (observers, pistons) uses the west, east, down, up, north, south order.
* The existing components keep MCHPRS's order. This only matters for same-tick races (see B).
* Redpiler has no update order: it evaluates nodes, not block updates.

### 8. Target block (P2, deferred)

**Vanilla.** A projectile hitting a target block gives 1 to 15 power by accuracy. As a
conductor it is a normal solid block, and dust always connects to it.
([wiki: Target](https://minecraft.wiki/w/Target))

Only the dust-connection part matters without entities, and MCHPRS treats the target block as
a normal block. Deferred.

### 9. to 13. Droppers, hoppers, daylight detectors, sculk sensors, entities (P3, deferred)

* **Droppers and dispensers**: fire on a rising edge, 4 game ticks (2 rt)
  later, and move items.
* **Hoppers**: move one item every 8 game ticks unless locked by power.
  MCHPRS models the lock and the comparator output only.
* **Daylight detectors** depend on the time of day.
* **Sculk sensors** react to vibrations with a 40-game-tick active phase and frequency output
  ([wiki](https://minecraft.wiki/w/Sculk_Sensor)).
* **Entities**: item, minecart and TNT entities.

All of these need an item and entity model that MCHPRS does not have. Out of scope for
computational redstone, which is agni's use.

### 14. Scheduled ticks per game tick (P3, counted)

**Vanilla.** "In Java Edition, the maximum number of scheduled ticks per game tick is 65,536"
([wiki: Tick, Scheduled tick](https://minecraft.wiki/w/Tick#Scheduled_tick)). The page does not
say what happens to the ticks beyond that.

**Here.** Neither engine has a limit: a build that has more ticks due in one game tick runs here
and may not run in the game. Both engines let a caller count them. On the interpreted engine the
ticks of a redstone tick are the entries of the tick list with `ticks_left <= 1` before
`tick_world`. On redpiler `Compiler::scheduled_ticks_run()` is the number run since the compile,
so its difference around a `tick` is that redstone tick's count; without `optimize` each
component is a node and the two counts are equal (`tests/torch_offs.rs`,
`scheduled_tick_count_equals_the_interpreted_engine`). A redstone tick is two game ticks.
Repeaters, torches, comparators, lamps and observers all wait an even number of game ticks, so
with inputs that change on redstone ticks the whole count falls in one game tick; only pistons
put work on the odd game tick, and the count then covers both.

## Fidelity decisions

### A. Game-tick phase (decided: game ticks in the interpreted engine; done)

Ordinary redstone runs only on even game ticks, because every delay is a whole number of
redstone ticks. Pistons can move work onto odd game ticks (section 5). The interpreted engine
now runs game ticks. Redpiler's direct backend runs pistons in game ticks beside its graph;
with dynamic pistons its scheduler also keeps ticks due in odd game ticks (section 5).

### B. Update order (decided: race detector first, then exact order)

Update order decides the order of scheduled ticks that fall in the same game tick with the same
priority. A circuit whose outcome depends on that order has a race.

1. **Race detector (done, interpreted engine).** With `RedstoneState::check_races` on,
   `tick_world` runs every group of two or more scheduled ticks that share a game tick and a
   priority twice on copy-on-write views of the world: once in scheduling order, once
   reversed. Reversing flips the relative order of every pair. A different result (blocks,
   block entities, pending ticks as a multiset, piston actions, moving blocks) is recorded in
   `RedstoneState::races`. The scheduling-order result is kept, so checking changes nothing.
   agni turns this on in parity mode and fails `sim-mc` on any race.
   Tests: `race_detector_*`.

   **Limits.**
   * Ties between neighbour updates that do not go through scheduled ticks (an update that
     changes a block at once, such as a lamp turning on) are not checked.
   * The check costs one copy of the pending tick list per tied group.
2. **Exact order (later).** Reproduce vanilla's update order, dust included, in the interpreted
   engine.

## Testing

`cargo test --release --test parity` runs every behaviour above on:

* the interpreted engine;
* redpiler's direct backend;
* redpiler with optimisations;

except pistons, which `tests/pistons.rs` checks block by block, tick by tick, against the
interpreted engine.
The harness in `tests/common` drives the interpreted engine with `tick_world`.
