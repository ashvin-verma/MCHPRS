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
| 5 | Pistons and sticky pistons | P1 | **done** in the interpreted engine, game-tick exact; redpiler **partial**: actuator pistons run, others **refused** |
| 6 | Dust on dust conducts vertically | P1 | **done** (parity mode) |
| 7 | Update order and BUD behaviour | P2 | **partial** |
| 8 | Target block power | P2 | deferred |
| 9 | Droppers and dispensers | P3 | deferred |
| 10 | Hoppers moving items | P3 | deferred |
| 11 | Daylight detectors | P3 | deferred |
| 12 | Sculk sensors | P3 | deferred |
| 13 | Entities (items, minecarts, TNT, falling blocks) | P3 | deferred |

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

**Deviation.** Turn-offs are stamped in redstone ticks. They only differ from game-tick stamps
for torches driven at odd game ticks, which only pistons can cause.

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

Pistons may not move other pistons, and two pistons' lines may not overlap. Everything else
with a piston is refused: the compile panics with the reason and position, and
`check_supported` reports them so the server can keep the interpreted engine.

An accepted piston is an output node whose inputs are what powers it. The direct backend
keeps a copy of the chunks around the pistons and runs the interpreted piston code on it, in
step with the graph: each redstone tick is two game ticks of scheduled ticks, block events and
moving blocks, as in `tick_world`. A piston whose power changed during a phase gets its block
update at the end of that phase; since a piston checks its power again when its action runs,
this gives the same result as updating it at once. Flushing writes the moved blocks into the
world; resetting also hands actions and moves under way, and the clock, back to the world, so
the interpreted engine carries on exactly. `-O` works: the piston node is an output.

Tests (`tests/pistons.rs`) run each world side by side on the interpreted engine and on
redpiler (with and without `-O`) and compare every block after every redstone tick: lever,
repeater (delays 1 to 4), torch and dust driven pistons and sticky pistons, 1 rt observer
pulses that make a sticky piston drop its block, a repeater-ring clock, the push limit, lever
pulses of 1 rt and flips within one tick, and resets in the middle of moves. Each rule has a
refusal test.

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

## Fidelity decisions

### A. Game-tick phase (decided: game ticks in the interpreted engine; done)

Ordinary redstone runs only on even game ticks, because every delay is a whole number of
redstone ticks. Pistons can move work onto odd game ticks (section 5). The interpreted engine
now runs game ticks. Redpiler's graph keeps whole redstone ticks; the pistons it accepts run
in game ticks beside it, and since their moves cannot reach the graph, no graph work falls on
odd game ticks.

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
