# 0012: Harmonic Balance Syntax and Diode Parameters

## Objective

Represent the circuit and harmonic-balance request from
[Deliverable 4](<../Deliverable 4.html>) in netlist syntax and validate them
in the circuit layer:

```text
* diode-RC parallel circuit (Deliverable 4)
I1 0 1 COS 10m 1kHz
D1 1 0 1e-14
R1 1 0 1k
C1 1 0 1u
.hb 1kHz 20
.end
```

```text
netlist text with .hb and optional diode parameters
-> parsed HB request and diode parameters
-> validated circuit ready for harmonic balance
-> existing MnaSystem (unchanged)
```

This is the first of three implementation stacks:

1. **0012:** `.hb` directive, optional diode parameters, and circuit validation.
2. [0013](0013-harmonic-balance-solver.md): real-Fourier harmonic balance solver.
3. [0014](0014-cli-plot-and-delivery.md): command line, CSV, plot, delivery.

## Scope

This plan covers:

- The `.hb frequency [harmonics]` directive in `crates/netlist`.
- Optional inline diode parameters `Dname anode cathode [Is [Vt]]`.
- Validation of `.hb` requests and diode parameters in `crates/circuit`.
- Highlighted diagnostics for the new syntax and validation errors.

`crates/mna` needs no changes: `MnaSystem` already exposes `g`, `c`,
`sources`, `layout`, `nonlinear`, `f`, and `df_dx`, and each `DiodeStamp`
already carries its own `saturation_current` and `thermal_voltage`.

## Open Decisions

The Deliverable 4 handout gives a schematic and prose rather than a netlist
snippet, leaving two syntax choices that can be adjusted during review:

1. **Diode `Is` (`1e-14` vs `1e-15`):** Deliverables 2 and 3 hardcoded
   `DEFAULT_SATURATION_CURRENT = 1e-15` because the D2 handout's expected
   values came from `1e-15` despite its text saying `1e-14`. In Deliverable 4,
   both the text (`Is = 10^-14 A`) and the reference plot
   (`PastedImage_7da57a8...png`, peak `0.684 V`, trough `-2.157 V`) use
   `1e-14 A`; `1e-15 A` shifts the peak to `0.742 V`. Supporting optional
   inline `Dname anode cathode [Is [Vt]]` preserves `1e-15` as the default so
   all D2/D3 tests stay untouched while D4 reproduces the plot verbatim.
2. **Current source prefix (`I` vs `J`):** The schematic labels the current
   source `J`, while SPICE (and `ferrispice`) uses `I`. Keep `I` (with
   terminals `0 1` because positive current flows from the first terminal to
   the second, matching the upward arrow in the schematic).

## The `.hb` Directive

```text
.hb frequency [harmonics]
```

- Case-insensitive directive name; 2 or 3 fields, otherwise `WrongFieldCount`.
- `frequency`: fundamental frequency `f0` in Hz, parsed with `parse_number`
  (so `1000`, `1k`, `1kHz` all work). This sets `ω = 2π·f0` and period
  `T = 1/f0`.
- `harmonics`: optional non-negative integer count `H` of harmonics above DC.
  When omitted, defaults to `DEFAULT_HB_HARMONICS = 3`.
  - Parsed strictly as a base-10 integer (no scale suffixes, decimals, or
    signs): `10`, `20`, etc.; `1.5`, `-3`, `1k`, or `abc` produce
    `InvalidHarmonicCount`.
- Multiple `.hb` records are rejected with `DuplicateHarmonicBalance { first }`
  pointing at the second record, matching `.tran`.
- A netlist may request any combination of `.dc`, `.tran`, and `.hb`.

### AST Representation

```rust
// crates/netlist/src/ast.rs
pub const DEFAULT_HB_HARMONICS: usize = 3;

pub enum Analysis {
    Dc,
    Tran { stop: f64, step: f64 },
    Hb { frequency: f64, harmonics: usize },
}

impl ParsedNetlist {
    /// `(frequency, harmonics)` of the `.hb` record, if there is one
    pub fn hb_request(&self) -> Option<(f64, usize)>;
}
```

`RawRecord` gains `Hb(NetlistPosition, ByteSpan, Vec<Token<'a>>)`.

## Optional Diode Parameters

```text
D<name> anode cathode
D<name> anode cathode Is
D<name> anode cathode Is Vt
```

- 3, 4, or 5 fields; fewer than 3 or more than 5 is `WrongFieldCount`.
- `Is` and `Vt` parse with `parse_number`, so `1e-14`, `10f`, `25m`, `0.025V`
  all work.
- Omitted parameters fall back to `DEFAULT_SATURATION_CURRENT` (`1e-15 A`) and
  `DEFAULT_THERMAL_VOLTAGE` (`0.025 V`) during `compile`.

```rust
// crates/netlist/src/ast.rs
ParsedKind::Diode {
    saturation_current: Option<f64>,
    thermal_voltage: Option<f64>,
}
```

`ElementKind::Diode { saturation_current: f64, thermal_voltage: f64 }` in
`crates/circuit` is unchanged.

## Validation (`crates/circuit`)

Add `validate_hb(parsed)` alongside `validate_transient(parsed)`:

- `frequency` must be finite and strictly positive (`> 0.0`); otherwise
  `HbRequestErrorKind::NonPositiveFrequency { frequency }`.
- `harmonics` must be at least `1`; otherwise
  `HbRequestErrorKind::ZeroHarmonics` (DC-only analysis belongs to `.dc`).

In `validate_parameters` for `ElementKind::Diode`:

- Both `saturation_current` (`Is`) and `thermal_voltage` (`Vt`) must be finite
  and strictly positive (`> 0.0`), reusing `NonFiniteParameter` and
  `NonPositiveParameter`.

Source-frequency compatibility with `f0` and `H` (checking that every non-zero
`COS`/`SIN` source has frequency `k · f0` with `1 <= k <= H`) is checked in
`0013` when `solve_hb` is invoked, because a circuit with `.hb` may also be
simulated with `.dc` or `.tran`, and the CLI may override `H`.

## Errors

All new errors carry `NetlistPosition` and `ByteSpan`:

- `ParseErrorKind::DuplicateHarmonicBalance { first }`
- `ParseErrorKind::InvalidHarmonicCount { value }`
- `CircuitError::HarmonicBalance(HbRequestError)` with
  `NonPositiveFrequency` and `ZeroHarmonics`
- Diode parameter errors reuse `ElementErrorKind::NonFiniteParameter` and
  `NonPositiveParameter`.

Update `bin/ferrispice/src/diagnostics.rs` so all new variants render with
source spans and actionable help text.

## Diff Stack

| Subject | Deliverable |
| --- | --- |
| `[1/4][d4][netlist] parse optional Is and Vt parameters on diode records` | `ParsedKind::Diode` optional fields, 3–5 field parsing, unit tests |
| `[2/4][d4][netlist] parse .hb directive` | `Analysis::Hb`, `RawRecord::Hb`, `hb_request()`, duplicate and integer errors |
| `[3/4][d4][circuit] validate .hb requests and diode parameters` | `HbRequestError`, diode `Is`/`Vt` resolution and positive-finite checks |
| `[4/4][d4][cli] surface .hb and diode parameter diagnostics` | Diagnostic rendering and help messages for the new error kinds |

## Test Plan

- Parse `.hb 1kHz 20`, `.hb 1000` (defaults to `harmonics = 3`), `.HB 60Hz 10`;
  reject `.hb`, `.hb 1k 2 3`, `.hb 1k 0.5`, `.hb 1k -2`, `.hb 1k 1k`, and
  duplicate `.hb` records with exact spans.
- Parse `D1 a b`, `D1 a b 1e-14`, `D1 a b 1e-14 25mV`; reject 2-field and
  6-field diode records; verify existing D2/D3 diode tests still pass.
- Compile validation rejects `frequency <= 0`, `harmonics == 0`, `Is <= 0`,
  `Vt <= 0`, and non-finite values.
- Parse and compile the Deliverable 4 netlist verbatim and confirm node `1`,
  `I1` polarity `(0, 1)`, `D1` with `Is = 1e-14, Vt = 0.025`, `R1 = 1000`,
  `C1 = 1e-6`, and `Hb { frequency: 1000.0, harmonics: 20 }`.

## Acceptance Criteria

- `.hb frequency [harmonics]` and `Dname anode cathode [Is [Vt]]` parse and
  validate with precise source spans.
- Existing Deliverable 1, 2, and 3 netlists and tests behave identically.
- `0013` can consume `Circuit`, `MnaSystem`, and `(frequency, harmonics)`
  without reparsing or changing `crates/mna`.
