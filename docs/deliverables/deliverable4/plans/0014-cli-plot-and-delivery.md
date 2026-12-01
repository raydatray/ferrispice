# 0014: Harmonic Balance CLI, Plot, and Deliverable Integration

## Objective

Run `.hb` from the `ferrispice` binary, inspect the HB matrices with
`--dump-hb`, print a harmonic-balance summary panel, export time-domain
waveforms to CSV, and plot them to SVG, completing
[Deliverable 4](<../Deliverable 4.html>).

```text
netlist file
-> parse and compile
-> --dump-hb:       Ḡ, C̄, Ω̄, B̄ (and X̄, F̄(X̄*) once solved)
-> .dc requested:   DC panel (unchanged)
-> .tran requested: transient panel / CSV / SVG (unchanged)
-> .hb requested:   harmonic balance -> summary panel, CSV, SVG plot
```

## Command Contract

```sh
cargo run -- examples/diode-rc-hb.cir
cargo run -- examples/diode-rc-hb.cir --harmonics 3 --dump-hb
cargo run -- examples/diode-rc-hb.cir --harmonics 30
cargo run -- examples/diode-rc-hb.cir --csv out/d4.csv
cargo run -- examples/diode-rc-hb.cir --plot out/d4.svg
cargo run -- examples/diode-rc-hb.cir --plot out/d4.svg --plot-nodes 1
```

- `--dump-hb`: assemble and print the harmonic balance system (`Ḡ`, `C̄`, `Ω̄`,
  `B̄`, and the harmonic unknown ordering `X̄` before solving, followed by
  `X̄*` and `F̄(X̄*)` after solving for nonlinear circuits). Requires `.hb` in
  the netlist; rejected with a clear command error otherwise.
- `--harmonics <H>`: optional CLI override for the `.hb` harmonic count `H`
  (must be `>= 1`), so harmonic convergence studies and readable `--dump-hb`
  runs don't require editing the netlist. Passing `--harmonics` without `.hb`
  in the netlist is a command error.
- `--csv <path>`: write every unknown at every time point; works for `.tran`
  or `.hb`.
- `--plot <path>` and `--plot-nodes a,b`: plot node voltages against time to
  SVG; works for `.tran` or `.hb`.
- **Combined `.tran` and `.hb` in one netlist:** both analyses run (DC, then
  transient, then HB) and print their summary panels. If `--csv` or `--plot`
  is passed when *both* `.tran` and `.hb` are present, exit with a clear error
  explaining the ambiguity rather than silently overwriting one file with the
  other.
- `--dump-mna` continues to print `G`, `C`, `b(t)`, and `f(x)` as before.
  `--dump-lu` and `--trace-newton` keep their operating-point meaning when
  `.dc` or `.tran` is present; if only `.hb` is requested, `--trace-newton`
  prints the HB Newton / source-stepping trace (or notes linear HB) and
  `--dump-lu` notes that LU dump applies to DC/operating-point matrices.

## `--dump-hb` Output

Follows the exact `--dump-mna` panel conventions in `bin/ferrispice/src/output.rs`:

- Prints before solving so `Ḡ`, `C̄`, `Ω̄`, and `B̄` remain visible if the solve
  fails:
  - Unknown-harmonic ordering (`0: V(1)[DC]`, `1: V(1)[cos 1]`, `2: V(1)[sin 1]`, ...)
  - `Ḡ` (`M·N × M·N`), `C̄` (`M·N × M·N`), `Ω̄` (`M·N × M·N`), and `B̄` (`M·N`)
- After solving:
  - Solved Fourier vector `X̄`
  - For nonlinear circuits, `F̄(X̄*)` evaluated at the converged `X̄*`

With the default `H = 3` (`N = 7`), a single-node circuit prints compact
`7 × 7` matrices that fit cleanly in a terminal; larger `H` uses the existing
matrix formatter.

## Summary Panel

```text
╭ harmonic balance analysis ───────────────────╮
│                                              │
│  * diode-RC parallel circuit (Deliverable 4) │
│                                              │
│  f0 = 1 kHz (T = 1 ms), 20 harmonics,        │
│  41 time samples                             │
│  43 Newton iterations                        │
│                                              │
│           DC       |H1|       min       max  │
│  V(1)  -0.6548 V  1.4655 V  -2.1567 V  0.6842 V │
│                                              │
│  wrote out/d4.csv                            │
│  wrote out/d4.svg                            │
│                                              │
╰──────────────────────────────────────────────╯
```

- Linear circuits say `linear: 21 decoupled harmonic blocks` (for `H = 20`)
  instead of Newton counts.
- Source-stepping runs report accepted/rejected stepping attempts, matching
  the DC summary style.

## CSV and Plot Reuse

Refactor `bin/ferrispice/src/csv.rs` and `bin/ferrispice/src/plot.rs` to
accept a small `WaveformTable` view (times slice + labeled columns / node
series) instead of `&TransientSolution` directly, so `.tran` and `.hb` share
one CSV renderer and one `plotters` SVG renderer without duplication.

### Time Grid for HB CSV and Plot

- **Default (matches handout plot):** write and plot the `N = 2H + 1` uniform
  DFT samples `t_n = n · T / N` (`n = 0..N-1`), with x-axis spanning `0..T`
  (for `f0 = 1 kHz`, `0` to `1 ms`). This directly mirrors
  `PastedImage_7da57a8ae2eb47afaa52853d73ab28a2_image.png`.

## Diagnostics

Extend `bin/ferrispice/src/diagnostics.rs` with `diagnostics::hb`:

- `HbError::Assembly` -> existing netlist/assembly diagnostic.
- `HbError::IncommensurateFrequency` and `HbError::HarmonicOutOfRange` ->
  highlight the offending source element's span in the netlist with help
  suggesting matching `f0` or increasing `H`.
- `HbError::Singular { harmonic, source }` -> report the singular harmonic
  index (e.g. `k = 0 (DC)` for a floating capacitor).
- `HbError::SourceStepping(failure)` -> reuse `failed_device` to highlight
  the overflowing diode's span when device evaluation ended the solve.

## Examples and Checks

Add:

- `examples/diode-rc-hb.cir` — the Deliverable 4 circuit with `.hb 1kHz 20`
  and `D1 1 0 1e-14`.
- `examples/rc-hb.cir` — a linear RC circuit with `.hb` for fast analytical
  end-to-end verification.

Update:

- `bin/ferrispice/tests/examples.rs` — run `diode-rc-hb.cir` and `rc-hb.cir`
  with `--csv` into a temp directory and assert selected time points match
  the reference values in `0013`.
- `bin/ferrispice/tests/cli.rs` — test `.hb` summary panel, `--dump-hb`
  (both with default `H = 3` and explicit `--harmonics`), `--harmonics`
  override and validation, `--csv` and `--plot` with `.hb`, ambiguity error
  when both `.tran` and `.hb` are present with `--csv`/`--plot`, and HB error
  diagnostics (incommensurate frequency, harmonic out of range, singular DC
  block).
- `bin/ferrispice/src/args.rs` and `output.rs` (`print_validation`) — mention
  `.hb`, `--harmonics`, and `--dump-hb` in help text.

## Report Notes

Document in the deliverable write-up:

- Netlist syntax chosen for `.hb frequency [harmonics]` (default `H = 3`) and
  optional inline diode `Is` (`1e-14 A` for Deliverable 4 while preserving
  `1e-15 A` default for Deliverables 2 and 3).
- Real Fourier basis (`N = 2H + 1` coefficients per unknown,
  `Ḡ X̄ + Ω̄ C̄ X̄ + F̄(X̄) = B̄`), analytic frequency-domain Jacobian
  `∂F̄/∂X̄ = Γ̄ (∂f/∂x) Γ̄⁻¹`, and source-stepping fallback.
- Comparison plot/numbers verifying Harmonic Balance (`H = 20`) against
  steady-state nonlinear Backward Euler (`15 ms`, `h = 1 μs`).
- Convergence behavior as `H` varies (e.g. `H = 3, 5, 10, 20, 30`).

## Diff Stack

| Subject | Deliverable |
| --- | --- |
| `[1/4][d4][cli] generalize CSV and SVG writers for waveform analyses` | Shared `WaveformTable` in `csv.rs` and `plot.rs`; transient output unchanged |
| `[2/4][d4][cli] run .hb analysis, --dump-hb, summary panel, and diagnostics` | `.hb` routing, `--harmonics`, `--dump-hb`, `print_hb`, `diagnostics::hb`, `--trace-newton` |
| `[3/4][d4][cli] export and plot harmonic balance waveforms` | `--csv`, `--plot`, `--plot-nodes` for `.hb`, ambiguity check with `.tran` |
| `[4/4][d4][cli] add harmonic balance examples and end-to-end checks` | `examples/diode-rc-hb.cir`, `examples/rc-hb.cir`, CLI and example tests |

## Test Plan

- Run `cargo fmt --check` and `cargo test --workspace --locked` after each diff.
- Verify `--dump-hb --harmonics 3` displays `Ḡ`, `C̄`, `Ω̄`, `B̄`, `X̄`, and
  `F̄(X̄*)` clearly on `examples/diode-rc-hb.cir`.
- Visually inspect the SVG generated by
  `cargo run -- examples/diode-rc-hb.cir --plot out/d4.svg` against
  `PastedImage_7da57a8ae2eb47afaa52853d73ab28a2_image.png`: same shape,
  peak `~0.684 V`, trough `~-2.157 V`, `V(0) ≈ -0.196 V`.
- Verify `--harmonics 3`, `5`, `10`, `20`, `30` run cleanly and converge
  toward steady-state Backward Euler.

## Acceptance Criteria

- `cargo run -- examples/diode-rc-hb.cir --plot out/d4.svg` reproduces the
  Deliverable 4 figure with no non-Rust dependencies.
- `--dump-hb` prints `Ḡ`, `C̄`, `Ω̄`, `B̄`, `X̄`, and `F̄(X̄*)`, even before/if
  solving fails.
- `--harmonics` lets the user vary `H` from the command line without editing
  the netlist.
- CSV exports every unknown at every HB sample point at full `f64` precision.
- All Deliverable 1, 2, and 3 commands and tests pass unchanged.
