# 0013: Harmonic Balance Solver

## Objective

Find the periodic steady-state solution of linear and nonlinear circuits
directly in the frequency domain using Harmonic Balance (HB), as required by
[Deliverable 4](<../Deliverable 4.html>):

```text
Ḡ X̄ + Ω̄ C̄ X̄ + F̄(X̄) = B̄
```

```text
compiled circuit + (frequency f0, harmonics H)
-> assemble MNA: G x + C dx/dt + f(x) = b(t)
-> build HbSystem: Ḡ, C̄, Ω̄, B̄, and DFT transforms Γ, Γ⁻¹
-> linear circuit:    solve decoupled harmonic blocks (k = 0..=H)
-> nonlinear circuit: Newton on (Ḡ + Ω̄ C̄) X̄ + F̄(X̄) = B̄
                      (with source stepping λ: 0 -> 1 if direct Newton fails)
-> HbSolution: X̄ (Fourier coefficients) + time-domain waveforms over one period
```

## Scope

New module `crates/solver/src/hb.rs`, plus a small internal refactor of
`crates/solver/src/newton.rs` so time-domain Newton and HB Newton share the
same iteration loop, convergence checks, and history types. Zero new crate
dependencies are added (`nalgebra` handles all real matrices and LU solves).

## Mathematical Formulation

Let `M = system.layout.len()` be the number of MNA unknowns, `f0` the
fundamental frequency, `ω = 2π·f0`, `T = 1/f0`, `H >= 1` the number of
harmonics, and `N = 2H + 1` the number of real Fourier coefficients per
unknown. The full HB system has dimension `M · N`.

### `X̄` — Unknown Fourier Vector (`x_bar`)

Each time-domain MNA unknown `x_i(t)` is represented by a truncated real
Fourier series:

```text
x_i(t) = a_{i,0} + Σ_{k=1..H} (a_{i,k} cos(kωt) + b_{i,k} sin(kωt))
```

`X̄` stacks each unknown's `N` coefficients in **unknown-major** order:

```text
X̄ = [ X_0 ; X_1 ; ... ; X_{M-1} ]     (length M·N)
X_i = [ a_{i,0}, a_{i,1}, b_{i,1}, ..., a_{i,H}, b_{i,H} ]ᵀ
```

Unknown `i` owns slice `[i*N .. (i+1)*N]`. Labels for inspection follow
`V(1)[DC]`, `V(1)[cos 1]`, `V(1)[sin 1]`, ..., `V(1)[sin H]`.

### `Γ⁻¹` and `Γ` — Real DFT Matrices (`gamma_inv`, `gamma`)

Sample one period uniformly at `t_n = n · T / N` for `n = 0..N-1`:

- **Inverse DFT (`Γ⁻¹`, `N × N`, frequency → time):**
  - column `0`: `1`
  - column `2k - 1`: `cos(k ω t_n)`
  - column `2k`: `sin(k ω t_n)`
- **Forward DFT (`Γ`, `N × N`, time → frequency):**
  Exact orthogonal inverse of `Γ⁻¹` for `N = 2H + 1`:
  - row `0`: `1 / N`
  - row `2k - 1`: `(2 / N) cos(k ω t_n)`
  - row `2k`: `(2 / N) sin(k ω t_n)`

`Γ · Γ⁻¹ = I_N` holds to machine precision, so no matrix inversion is needed.
Across all `M` unknowns, the block-diagonal transforms are `Γ̄ = I_M ⊗ Γ` and
`Γ̄⁻¹ = I_M ⊗ Γ⁻¹`.

*(Review note: critically sampled `N = 2H + 1` matches the textbook square
formulation and reproduces the 41-point reference plot in Deliverable 4. An
oversampled time grid `K > N` for the nonlinear evaluation would reduce
aliasing at very small `H`, at the cost of a rectangular `N × K` transform.
At `H = 20`, critical sampling already matches steady-state Backward Euler
within `10 mV`.)*

### `Ḡ` — Conductance Matrix (`g_bar`)

Each scalar entry `G_{i,j}` of the MNA conductance matrix expands into an
`N × N` scaled identity block:

```text
Ḡ = G ⊗ I_N     (size M·N × M·N)
```

### `C̄` and `Ω̄` — Dynamic and Differentiation Matrices (`c_bar`, `omega_bar`)

Each scalar entry `C_{i,j}` of the MNA dynamic matrix expands into an
`N × N` scaled identity block:

```text
C̄ = C ⊗ I_N     (size M·N × M·N)
```

Differentiating `a_k cos(kωt) + b_k sin(kωt)` gives
`kω b_k cos(kωt) - kω a_k sin(kωt)`. Define the single-unknown `N × N`
differentiation block `Ω` and its block-diagonal expansion `Ω̄`:

```text
Ω = block_diag( 0, [ 0   ω ], [ 0   2ω ], ..., [ 0   Hω ] )
                   [-ω   0 ]  [-2ω   0 ]       [-Hω   0 ]

Ω̄ = I_M ⊗ Ω     (size M·N × M·N)
```

Because `C̄` and `Ω̄` commute (`Ω̄ C̄ = C̄ Ω̄ = C ⊗ Ω`), every linear element
(resistors, capacitors, inductors via `-L` in `C`, voltage sources, and
controlled sources) enters the HB equation automatically through `Ḡ + Ω̄ C̄`.

### `B̄` — Frequency-Domain Source Vector (`b_bar`)

Built from `system.sources` (length `M · N`), placing each independent source
directly into the matching harmonic slot of unknown row `term.row`:

| Source waveform | Contribution to `B̄` at unknown `term.row` |
| --- | --- |
| `Dc(v)` | `a_0 += sign * v` |
| `Cos { amplitude, frequency }` | if `frequency ≈ k · f0` and `1 <= k <= H`: `a_k += sign * amplitude` |
| `Sin { amplitude, frequency }` | if `frequency ≈ k · f0` and `1 <= k <= H`: `b_k += sign * amplitude` |

Sources with `amplitude == 0` contribute nothing and skip frequency checks.
Otherwise:

- If `frequency / f0` is not within `FREQ_TOLERANCE = 1e-9` of a positive
  integer `k`, return `HbError::IncommensurateFrequency { element, source_frequency, fundamental }`.
- If `k > H`, return `HbError::HarmonicOutOfRange { element, harmonic: k, max_harmonics: H }`.

### `F̄(X̄)` and `∂F̄/∂X̄` — Nonlinear Vector and Analytic Jacobian (`f_bar`, `df_bar_dx_bar`)

For any candidate `X̄`:

1. **Frequency → time:** for each unknown `i = 0..M`, compute
   `x_i(t_n) = (Γ⁻¹ X_i)_n`, giving `N` time-domain MNA vectors
   `x(t_0), ..., x(t_{N-1})`.
2. **Device evaluation:** at each sample `n = 0..N-1`, call `system.f(&x(t_n))`
   and `system.df_dx(&x(t_n))`. Any diode overflow returns `DeviceError`
   preserving the offending diode's `ElementId`.
3. **`F̄(X̄)` (time → frequency):** for each unknown `i`,
   `F̄_i(X̄) = Γ · [f_i(x(t_0)), ..., f_i(x(t_{N-1}))]ᵀ`.
4. **Analytic Jacobian (`∂F̄/∂X̄`):**
   Block `(i, j)` of size `N × N` is:

```text
(∂F̄ / ∂X̄)_{i,j} = Γ · diag( g_{i,j}(t_0), ..., g_{i,j}(t_{N-1}) ) · Γ⁻¹
```

   where `g_{i,j}(t_n) = (∂f_i / ∂x_j)(x(t_n))`. Only blocks `(i, j)` touched
   by at least one nonlinear device are computed; all other blocks are zero.
   The full HB Jacobian is `J̄(X̄) = Ḡ + Ω̄ C̄ + ∂F̄/∂X̄`.

## `HbSystem` Representation

Mirroring `MnaSystem`, assembling the HB matrices is separated from solving so
`--dump-hb` (0014) can inspect `Ḡ`, `C̄`, `Ω̄`, and `B̄` even if a solve fails:

```rust
pub struct HbSystem {
    pub g_bar: DMatrix<f64>,
    pub c_bar: DMatrix<f64>,
    pub omega_bar: DMatrix<f64>,
    pub b_bar: DVector<f64>,
    pub frequency: f64,
    pub harmonics: usize,
    pub layout: UnknownLayout,
    // internal: base MnaSystem, N×N `gamma` and `gamma_inv`, sample `times`
}

impl HbSystem {
    /// `Ḡ + Ω̄ C̄`
    pub fn linear_matrix(&self) -> DMatrix<f64>;
    /// `F̄(X̄) = Γ̄ f(Γ̄⁻¹ X̄)`
    pub fn f_bar(&self, x_bar: &DVector<f64>) -> Result<DVector<f64>, DeviceError>;
    /// `∂F̄/∂X̄ = Γ̄ (∂f/∂x) Γ̄⁻¹`
    pub fn df_bar_dx_bar(&self, x_bar: &DVector<f64>) -> Result<DMatrix<f64>, DeviceError>;
    /// whether `F̄(X̄)` is identically zero
    pub fn is_linear(&self) -> bool;
    /// human-readable labels for the `M · N` entries of `X̄`
    pub fn labels(&self) -> Vec<String>;
}

pub fn assemble_hb(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
) -> Result<HbSystem, HbError>;
```

## Linear Circuits

When `hb.is_linear()`, harmonics decouple completely:

- **DC (`k = 0`):** solve `G x_0 = b_0` (size `M`).
- **Each harmonic `k = 1..=H`:** solve the `2M × 2M` block for `[a_k; b_k]`:

```text
[  G     kω C ] [ a_k ] = [ b_{cos,k} ]
[ -kω C   G   ] [ b_k ]   [ b_{sin,k} ]
```

Each block is solved with `solve_linear` and assembled back into `x_bar`.
This costs `O(H · M³)` instead of `O((H · M)³)` and catches a singular
harmonic (e.g. a floating capacitor at `k = 0`) with
`HbError::Singular { harmonic, source }`.

## Nonlinear Circuits

### Shared Newton Core and Source Stepping

`crates/solver/src/newton.rs` extracts an internal helper
`solve_newton_system(a, r, initial, voltage_unknown, options, eval_f, eval_df_dx)`
used by both time-domain `solve_newton` and HB:

- `a = Ḡ + Ω̄ C̄`, `r = λ B̄`, `eval_f = |x_bar| hb.f_bar(x_bar)`,
  `eval_df_dx = |x_bar| hb.df_bar_dx_bar(x_bar)`.
- `voltage_unknown` has length `M · N`: all `N` coefficients of a node-voltage
  unknown use `vntol` for updates and `abstol` for KCL residuals; all `N`
  coefficients of a branch-current unknown use `abstol` for updates and
  `vntol` for branch residuals.
- Direct Newton is attempted first from `X̄ = 0` with `NewtonOptions::default()`.
  (For the Deliverable 4 circuit at `H = 20`, direct Newton converges in ~43
  iterations.)
- If direct Newton fails (e.g. exponential overflow or iteration limit on a
  stiffer circuit), HB falls back to **source stepping** using `advance(0.0, 1.0, ...)`
  from `stepping.rs` with `SOURCE_STEPPING`, solving
  `(Ḡ + Ω̄ C̄) X̄ + F̄(X̄) = λ B̄` from the last accepted `λ`. At `λ = 0`, `X̄ = 0`
  is an exact solution.

## Results

```rust
pub struct HbOptions {
    pub newton: NewtonOptions,
}

pub enum HbMethod {
    Linear,
    Newton(NewtonSolution),
    SourceStepping {
        direct: NewtonError,
        stepping: SteppingOutcome<NewtonSolution, NewtonError>,
    },
}

pub struct HarmonicComponent {
    pub harmonic: usize, // 1..=H
    pub cos: f64,        // a_k
    pub sin: f64,        // b_k
    pub magnitude: f64,  // hypot(a_k, b_k)
    pub phase: f64,      // atan2(-b_k, a_k), so a cos + b sin = mag * cos(kωt + phase)
}

pub struct UnknownSpectrum {
    pub dc: f64,
    pub harmonics: Vec<HarmonicComponent>,
}

pub struct HbSolution {
    layout: UnknownLayout,
    frequency: f64,
    harmonics: usize,
    /// solved Fourier vector `X̄` in unknown-major order (length M * (2H + 1))
    x_bar: DVector<f64>,
    /// uniform DFT sample times t_n = n * T / N for n = 0..N-1
    times: Vec<f64>,
    /// time-domain MNA state vectors `x(t_n) = (Γ̄⁻¹ X̄)_n`
    states: Vec<DVector<f64>>,
    element_currents: Vec<(ElementId, Vec<f64>)>,
    method: HbMethod,
}

impl HbSolution {
    pub fn frequency(&self) -> f64;
    pub fn period(&self) -> f64;
    pub fn harmonics(&self) -> usize;
    pub fn layout(&self) -> &UnknownLayout;
    pub fn x_bar(&self) -> &DVector<f64>;
    pub fn method(&self) -> &HbMethod;
    pub fn is_nonlinear(&self) -> bool;
    pub fn newton_iterations(&self) -> usize;

    /// Fourier spectrum of one unknown or node
    pub fn unknown_spectrum(&self, index: usize) -> UnknownSpectrum;
    pub fn node_spectrum(&self, node: NodeId) -> Option<UnknownSpectrum>;

    /// time-domain samples at the N = 2H + 1 DFT grid points
    pub fn times(&self) -> &[f64];
    pub fn states(&self) -> &[DVector<f64>];
    pub fn node_voltage(&self, node: NodeId) -> Option<Vec<f64>>;
    pub fn element_current(&self, element: ElementId) -> Option<Vec<f64>>;
    pub fn columns(&self) -> impl Iterator<Item = (&Unknown, Vec<f64>)>;

    /// evaluate the Fourier series continuously at any time `t`
    pub fn state_at(&self, t: f64) -> DVector<f64>;
    pub fn node_voltage_at(&self, node: NodeId, t: f64) -> Option<f64>;
}

pub fn solve_hb(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
) -> Result<HbSolution, HbError>;

pub fn solve_hb_with(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
    options: &HbOptions,
) -> Result<HbSolution, HbError>;
```

### Element Currents in HB

- **Capacitor:** in the frequency domain, `Ī_C = C · Ω · V̄_C`, transformed to
  time via `Γ⁻¹` (exact spectral derivative, avoiding finite-difference error).
- **Current source:** evaluated from `waveform.value_at(t_n)`.
- **Inductor, voltage source, VCVS, CCVS:** read directly from their branch
  unknown in `states[n]`.
- **Resistor, VCCS, CCCS, diode:** reuse `dc::element_current` at `states[n]`.

## Errors

```rust
pub enum HbError {
    Assembly(AssemblyError),
    IncommensurateFrequency {
        element: ElementId,
        name: String,
        source_frequency: f64,
        fundamental: f64,
    },
    HarmonicOutOfRange {
        element: ElementId,
        name: String,
        harmonic: usize,
        max_harmonics: usize,
    },
    Singular {
        harmonic: usize,
        source: SolveError,
    },
    SourceStepping(Box<SourceSteppingFailure>),
}
```

## Diff Stack

| Subject | Deliverable |
| --- | --- |
| `[1/4][d4][solver] extract shared Newton core for general nonlinear systems` | Internal `solve_newton_system` in `newton.rs`; all D2/D3 tests unchanged |
| `[2/4][d4][solver] assemble HbSystem (Ḡ, C̄, Ω̄, B̄) and solve linear HB` | `assemble_hb`, real DFT, `HbSystem`, decoupled linear path, `HbSolution` |
| `[3/4][d4][solver] solve nonlinear HB with F̄(X̄), analytic Jacobian, and source stepping` | `f_bar`, `df_bar_dx_bar`, direct Newton + `advance` source stepping, element currents |
| `[4/4][d4][solver] validate harmonic balance analytically and against transient` | Unit and integration tests including Deliverable 4 circuit and BE cross-check |

## Test Plan

1. **DFT & `Ω̄` identities:**
   - `Γ · Γ⁻¹ == I_N` to `1e-13` for `H = 1, 3, 20`.
   - `Ω` differentiates `cos(kωt)` and `sin(kωt)` exactly.
   - `HbSystem` dimensions and `Ḡ`, `C̄`, `Ω̄`, `B̄` entries match `G ⊗ I_N`,
     `C ⊗ I_N`, `I_M ⊗ Ω`, and source projections.
2. **Analytical linear circuits (exact to ~`1e-12`):**
   - RC low-pass driven by `COS` and `SIN`: matches phasor
     `H(jω) = 1 / (1 + jωRC)` in amplitude and phase.
   - RL circuit driven by `COS`: checks inductor `-L` sign in `C̄`.
   - Multi-harmonic linear circuit (`DC + f0 + 3f0` sources): every harmonic
     matches superposition independently.
3. **Error handling:**
   - Floating capacitor fails at `harmonic = 0` (`HbError::Singular`).
   - Source at `1.5 kHz` with `f0 = 1 kHz` returns `IncommensurateFrequency`.
   - Source at `5 kHz` with `f0 = 1 kHz, H = 3` returns `HarmonicOutOfRange`.
4. **Deliverable 4 nonlinear circuit (`I = 10 mA cos(2π·1000t)`, `Is = 1e-14`,
   `Vt = 0.025`, `R = 1 kΩ`, `C = 1 μF`, `H = 20`, `N = 41`):**

   Reference values from an independent Python HB solver:

   | Sample `n` | `t` (ms) | `V(1)` (V) |
   | --- | --- | --- |
   | 0 | 0.000000 | -0.195986 |
   | 5 | 0.121951 | 0.684208 |
   | 10 | 0.243902 | 0.625280 |
   | 20 | 0.487805 | -0.869252 |
   | 29 | 0.707317 | -2.156651 |
   | 40 | 0.975610 | -0.448725 |

   Dominant harmonics in `X̄`: `DC = -0.654801 V`, `|H1| = 1.465482 V`
   (`-74.59°`), `|H2| = 0.091364 V`, `|H3| = 0.051871 V`.

   Additional checks:
   - Frequency-domain residual `‖(Ḡ + Ω̄ C̄) X̄ + F̄(X̄) - B̄‖_∞ < 1e-11 A`.
   - **Backward Euler cross-validation:** run `solve_transient` for `15 ms`
     at `h = 1 μs`, compare the final period `[14 ms, 15 ms]` against
     `HbSolution::node_voltage_at(n1, t)` and assert max difference `< 10 mV`
     at `H = 20`, shrinking further at `H = 30`.
   - **Source stepping fallback:** run with a larger current (or tiny
     `max_iterations` hook) to verify `HbMethod::SourceStepping` converges when
     direct Newton fails.

## Acceptance Criteria

- `assemble_hb` exposes `g_bar`, `c_bar`, `omega_bar`, `b_bar`, `f_bar`, and
  `df_bar_dx_bar` directly for both solving and `--dump-hb`.
- Linear HB solves decoupled blocks and matches phasor theory to machine precision.
- Nonlinear HB reproduces the Deliverable 4 reference table and agrees with
  steady-state Backward Euler from Deliverable 3.
- Source stepping recovers when direct Newton fails, and failures never return
  partial solutions.
- `crates/solver` adds no new external dependencies.
