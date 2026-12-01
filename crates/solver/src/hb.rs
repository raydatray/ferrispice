use std::f64::consts::TAU;

use ferrispice_circuit::{Circuit, ElementId, ElementKind, NodeId, Waveform};
use ferrispice_mna::{
    AssemblyError, DeviceError, MnaSystem, Unknown, UnknownKind, UnknownLayout, assemble,
};
use nalgebra::{DMatrix, DVector};
use thiserror::Error;

use crate::dc::element_current as dc_element_current;
use crate::newton::solve_newton_system;
use crate::{
    NewtonError, NewtonOptions, NewtonSolution, SOURCE_STEPPING, SolveError, SourceSteppingFailure,
    SteppingOutcome, advance, solve_linear,
};

/// relative tolerance for checking whether a source frequency is an integer
/// harmonic multiple of the fundamental frequency
const FREQ_TOLERANCE: f64 = 1e-9;

#[derive(Clone, Debug, Error, PartialEq)]
pub enum HbError {
    #[error(transparent)]
    Assembly(#[from] AssemblyError),

    #[error(
        "source {name:?} has frequency {source_frequency} Hz, which is not an integer multiple \
         of the fundamental frequency {fundamental} Hz"
    )]
    IncommensurateFrequency {
        element: ElementId,
        name: String,
        source_frequency: f64,
        fundamental: f64,
    },

    #[error(
        "source {name:?} lies at harmonic {harmonic}, exceeding the configured limit of \
         {max_harmonics} harmonics"
    )]
    HarmonicOutOfRange {
        element: ElementId,
        name: String,
        harmonic: usize,
        max_harmonics: usize,
    },

    #[error("harmonic {harmonic} block is singular or failed linear checks: {source}")]
    Singular {
        harmonic: usize,
        #[source]
        source: SolveError,
    },

    #[error(transparent)]
    SourceStepping(#[from] Box<SourceSteppingFailure>),
}

/// how Newton iterates during a nonlinear harmonic balance solve
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HbOptions {
    pub newton: NewtonOptions,
}

/// how the harmonic balance solution was obtained
#[derive(Clone, Debug, PartialEq)]
pub enum HbMethod {
    /// linear circuit: decoupled solves for harmonics `k = 0..=H`
    Linear,
    /// Newton-Raphson on the full circuit from `X̄ = 0`
    Newton(NewtonSolution),
    /// direct Newton failed, so `B̄` was ramped with `λ ∈ [0, 1]`
    SourceStepping {
        direct: NewtonError,
        stepping: SteppingOutcome<NewtonSolution, NewtonError>,
    },
}

impl HbMethod {
    fn final_newton(&self) -> Option<&NewtonSolution> {
        match self {
            Self::Linear => None,
            Self::Newton(solution) => Some(solution),
            Self::SourceStepping { stepping, .. } => Some(&stepping.state),
        }
    }
}

/// one harmonic `k >= 1`: `a_k cos(kωt) + b_k sin(kωt) = magnitude · cos(kωt + phase)`
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HarmonicComponent {
    pub harmonic: usize,
    pub cos: f64,
    pub sin: f64,
    pub magnitude: f64,
    pub phase: f64,
}

/// DC component and harmonics `1..=H` of one unknown
#[derive(Clone, Debug, PartialEq)]
pub struct UnknownSpectrum {
    pub dc: f64,
    pub harmonics: Vec<HarmonicComponent>,
}

/// assembled harmonic balance system: `Ḡ X̄ + Ω̄ C̄ X̄ + F̄(X̄) = B̄`
///
/// uses the real Fourier basis with `N = 2H + 1` coefficients per MNA unknown
/// in unknown-major order: `[a_0, a_1, b_1, ..., a_H, b_H]`
#[derive(Clone, Debug, PartialEq)]
pub struct HbSystem {
    /// `Ḡ = G ⊗ I_N`
    pub g_bar: DMatrix<f64>,
    /// `C̄ = C ⊗ I_N`
    pub c_bar: DMatrix<f64>,
    /// `Ω̄ = I_M ⊗ Ω`
    pub omega_bar: DMatrix<f64>,
    /// frequency-domain source vector `B̄`
    pub b_bar: DVector<f64>,
    pub frequency: f64,
    pub harmonics: usize,
    pub layout: UnknownLayout,
    system: MnaSystem,
    /// `N × N` single-unknown differentiation block `Ω`
    omega: DMatrix<f64>,
    /// `N × N` forward real DFT (time → frequency)
    gamma: DMatrix<f64>,
    /// `N × N` inverse real DFT (frequency → time)
    gamma_inv: DMatrix<f64>,
    /// uniform sample times `t_n = n · T / N` for `n = 0..N-1`
    times: Vec<f64>,
}

impl HbSystem {
    /// `N = 2H + 1`, the number of real Fourier coefficients (and time samples)
    /// per MNA unknown
    pub fn samples(&self) -> usize {
        2 * self.harmonics + 1
    }

    /// `T = 1 / f0`, the fundamental period in seconds
    pub fn period(&self) -> f64 {
        1.0 / self.frequency
    }

    /// uniform DFT sample times `t_n = n · T / N` for `n = 0..N-1`
    pub fn times(&self) -> &[f64] {
        &self.times
    }

    /// whether `F̄(X̄)` is identically zero
    pub fn is_linear(&self) -> bool {
        self.system.is_linear()
    }

    /// `Ḡ + Ω̄ C̄`, formed directly by blocks (`G ⊗ I_N + C ⊗ Ω`)
    pub fn linear_matrix(&self) -> DMatrix<f64> {
        let unknowns = self.layout.len();
        let n = self.samples();
        let dim = unknowns * n;
        let mut matrix = self.g_bar.clone();
        let w = TAU * self.frequency;

        for row in 0..unknowns {
            for col in 0..unknowns {
                let c_val = self.system.c[(row, col)];
                if c_val == 0.0 {
                    continue;
                }
                let r0 = row * n;
                let c0 = col * n;
                for k in 1..=self.harmonics {
                    let kwc = (k as f64) * w * c_val;
                    matrix[(r0 + 2 * k - 1, c0 + 2 * k)] += kwc;
                    matrix[(r0 + 2 * k, c0 + 2 * k - 1)] -= kwc;
                }
            }
        }

        debug_assert_eq!(matrix.shape(), (dim, dim));
        matrix
    }

    /// `N × N` forward DFT matrix `Γ` (time → frequency)
    pub fn gamma(&self) -> &DMatrix<f64> {
        &self.gamma
    }

    /// `N × N` inverse DFT matrix `Γ⁻¹` (frequency → time)
    pub fn gamma_inv(&self) -> &DMatrix<f64> {
        &self.gamma_inv
    }

    /// human-readable labels for the `M · N` entries of `X̄`
    pub fn labels(&self) -> Vec<String> {
        hb_labels(&self.layout, self.harmonics)
    }

    /// transform `X̄` to `N` time-domain MNA state vectors `x(t_n) = (Γ̄⁻¹ X̄)_n`
    pub fn to_time_domain(&self, x_bar: &DVector<f64>) -> Vec<DVector<f64>> {
        let unknowns = self.layout.len();
        let n = self.samples();
        let mut states = vec![DVector::zeros(unknowns); n];

        for unknown in 0..unknowns {
            let coeffs = x_bar.rows(unknown * n, n);
            let samples = &self.gamma_inv * coeffs;
            for (state, &value) in states.iter_mut().zip(samples.iter()) {
                state[unknown] = value;
            }
        }

        states
    }

    /// `F̄(X̄) = Γ̄ f(Γ̄⁻¹ X̄)`
    pub fn f_bar(&self, x_bar: &DVector<f64>) -> Result<DVector<f64>, DeviceError> {
        let unknowns = self.layout.len();
        let n = self.samples();
        let states = self.to_time_domain(x_bar);

        let mut f_time = Vec::with_capacity(n);
        for state in &states {
            f_time.push(self.system.f(state)?);
        }

        let mut f_bar = DVector::zeros(unknowns * n);
        let mut column = DVector::zeros(n);
        for unknown in 0..unknowns {
            for (slot, f_n) in column.iter_mut().zip(&f_time) {
                *slot = f_n[unknown];
            }
            let freq = &self.gamma * &column;
            f_bar.rows_mut(unknown * n, n).copy_from(&freq);
        }

        Ok(f_bar)
    }

    /// analytic frequency-domain Jacobian `∂F̄/∂X̄ = Γ̄ (∂f/∂x) Γ̄⁻¹`
    pub fn df_bar_dx_bar(&self, x_bar: &DVector<f64>) -> Result<DMatrix<f64>, DeviceError> {
        let unknowns = self.layout.len();
        let n = self.samples();
        let dim = unknowns * n;
        let states = self.to_time_domain(x_bar);

        let mut df_time = Vec::with_capacity(n);
        for state in &states {
            df_time.push(self.system.df_dx(state)?);
        }

        let mut jacobian = DMatrix::zeros(dim, dim);
        let mut scaled = DMatrix::zeros(n, n);

        for row in 0..unknowns {
            for col in 0..unknowns {
                let any_nonzero = df_time.iter().any(|mat| mat[(row, col)] != 0.0);
                if !any_nonzero {
                    continue;
                }

                // `scaled = diag(g_{row,col}(t_0..t_{N-1})) * Γ⁻¹`
                for sample in 0..n {
                    let g = df_time[sample][(row, col)];
                    for coeff in 0..n {
                        scaled[(sample, coeff)] = g * self.gamma_inv[(sample, coeff)];
                    }
                }

                let block = &self.gamma * &scaled;
                jacobian
                    .view_mut((row * n, col * n), (n, n))
                    .copy_from(&block);
            }
        }

        Ok(jacobian)
    }
}

/// solved harmonic balance state: Fourier vector `X̄` plus time-domain waveforms
#[derive(Clone, Debug, PartialEq)]
pub struct HbSolution {
    layout: UnknownLayout,
    frequency: f64,
    harmonics: usize,
    x_bar: DVector<f64>,
    times: Vec<f64>,
    states: Vec<DVector<f64>>,
    element_currents: Vec<(ElementId, Vec<f64>)>,
    method: HbMethod,
}

impl HbSolution {
    pub fn frequency(&self) -> f64 {
        self.frequency
    }

    pub fn period(&self) -> f64 {
        1.0 / self.frequency
    }

    pub fn harmonics(&self) -> usize {
        self.harmonics
    }

    pub fn layout(&self) -> &UnknownLayout {
        &self.layout
    }

    /// solved Fourier vector `X̄` in unknown-major order (length `M * (2H + 1)`)
    pub fn x_bar(&self) -> &DVector<f64> {
        &self.x_bar
    }

    /// human-readable labels for each entry of `x_bar()`
    pub fn x_bar_labels(&self) -> Vec<String> {
        hb_labels(&self.layout, self.harmonics)
    }

    pub fn method(&self) -> &HbMethod {
        &self.method
    }

    pub fn is_nonlinear(&self) -> bool {
        !matches!(self.method, HbMethod::Linear)
    }

    /// Newton iterations across every attempt; zero for linear circuits
    pub fn newton_iterations(&self) -> usize {
        match &self.method {
            HbMethod::Linear => 0,
            HbMethod::Newton(solution) => solution.iterations.len(),
            HbMethod::SourceStepping { direct, stepping } => {
                direct.iterations.len()
                    + stepping
                        .attempts
                        .iter()
                        .map(|attempt| match &attempt.outcome {
                            Ok(solution) => solution.iterations.len(),
                            Err(error) => error.iterations.len(),
                        })
                        .sum::<usize>()
            }
        }
    }

    /// `J̄ = Ḡ + Ω̄ C̄ + ∂F̄/∂X̄` at the converged `X̄`; `None` for linear circuits
    pub fn jacobian(&self) -> Option<&DMatrix<f64>> {
        self.method
            .final_newton()
            .map(|solution| &solution.jacobian)
    }

    /// DC component and harmonics `1..=H` of MNA unknown `index`
    pub fn unknown_spectrum(&self, index: usize) -> UnknownSpectrum {
        let n = 2 * self.harmonics + 1;
        let offset = index * n;
        let dc = self.x_bar[offset];
        let harmonics = (1..=self.harmonics)
            .map(|k| {
                let cos = self.x_bar[offset + 2 * k - 1];
                let sin = self.x_bar[offset + 2 * k];
                HarmonicComponent {
                    harmonic: k,
                    cos,
                    sin,
                    magnitude: cos.hypot(sin),
                    phase: (-sin).atan2(cos),
                }
            })
            .collect();

        UnknownSpectrum { dc, harmonics }
    }

    /// Fourier spectrum of a node voltage; ground is identically zero
    pub fn node_spectrum(&self, node: NodeId) -> Option<UnknownSpectrum> {
        if node.is_ground() {
            return Some(UnknownSpectrum {
                dc: 0.0,
                harmonics: (1..=self.harmonics)
                    .map(|harmonic| HarmonicComponent {
                        harmonic,
                        cos: 0.0,
                        sin: 0.0,
                        magnitude: 0.0,
                        phase: 0.0,
                    })
                    .collect(),
            });
        }
        let index = self.layout.node_index(node)?;
        Some(self.unknown_spectrum(index))
    }

    /// uniform DFT sample times `t_n = n · T / N` for `n = 0..N-1`
    pub fn times(&self) -> &[f64] {
        &self.times
    }

    /// time-domain MNA state vectors at each point in `times()`
    pub fn states(&self) -> &[DVector<f64>] {
        &self.states
    }

    /// the node's voltage at each DFT sample point; ground is zero throughout
    pub fn node_voltage(&self, node: NodeId) -> Option<Vec<f64>> {
        if node.is_ground() {
            return Some(vec![0.0; self.times.len()]);
        }
        let index = self.layout.node_index(node)?;
        Some(self.column(index))
    }

    /// the element's current at each DFT sample point, from positive to negative
    pub fn element_current(&self, element: ElementId) -> Option<Vec<f64>> {
        self.element_currents
            .iter()
            .find(|(id, _)| *id == element)
            .map(|(_, current)| current.clone())
    }

    /// each unknown with its values at every DFT sample point, in layout order
    pub fn columns(&self) -> impl Iterator<Item = (&Unknown, Vec<f64>)> {
        self.layout
            .unknowns()
            .iter()
            .enumerate()
            .map(|(index, unknown)| (unknown, self.column(index)))
    }

    /// evaluate the Fourier series continuously at any time `t`, in seconds
    pub fn state_at(&self, t: f64) -> DVector<f64> {
        let unknowns = self.layout.len();
        let n = 2 * self.harmonics + 1;
        let w = TAU * self.frequency;
        let mut state = DVector::zeros(unknowns);

        let cos_sin: Vec<(f64, f64)> = (1..=self.harmonics)
            .map(|k| {
                let angle = (k as f64) * w * t;
                (angle.cos(), angle.sin())
            })
            .collect();

        for unknown in 0..unknowns {
            let offset = unknown * n;
            let mut value = self.x_bar[offset];
            for (k_idx, &(cos_val, sin_val)) in cos_sin.iter().enumerate() {
                let k = k_idx + 1;
                value +=
                    self.x_bar[offset + 2 * k - 1] * cos_val + self.x_bar[offset + 2 * k] * sin_val;
            }
            state[unknown] = value;
        }

        state
    }

    /// evaluate one node's voltage continuously at any time `t`
    pub fn node_voltage_at(&self, node: NodeId, t: f64) -> Option<f64> {
        if node.is_ground() {
            return Some(0.0);
        }
        let index = self.layout.node_index(node)?;
        let n = 2 * self.harmonics + 1;
        let offset = index * n;
        let w = TAU * self.frequency;

        let mut value = self.x_bar[offset];
        for k in 1..=self.harmonics {
            let angle = (k as f64) * w * t;
            value += self.x_bar[offset + 2 * k - 1] * angle.cos()
                + self.x_bar[offset + 2 * k] * angle.sin();
        }
        Some(value)
    }

    fn column(&self, index: usize) -> Vec<f64> {
        self.states.iter().map(|state| state[index]).collect()
    }
}

/// assemble the harmonic balance system `Ḡ X̄ + Ω̄ C̄ X̄ + F̄(X̄) = B̄` without
/// solving it
///
/// # Panics
///
/// if `frequency` is not positive and finite, or `harmonics == 0`
pub fn assemble_hb(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
) -> Result<HbSystem, HbError> {
    assert!(
        frequency.is_finite() && frequency > 0.0 && harmonics >= 1,
        "harmonic balance requires a positive finite frequency and harmonics >= 1"
    );

    let system = assemble(circuit)?;
    let _span = tracing::debug_span!(
        "assemble_hb",
        unknowns = system.layout.len(),
        frequency,
        harmonics
    )
    .entered();

    let unknowns = system.layout.len();
    let n = 2 * harmonics + 1;
    let dim = unknowns * n;
    let period = 1.0 / frequency;
    let w = TAU * frequency;

    let times: Vec<f64> = (0..n)
        .map(|sample| (sample as f64) * period / (n as f64))
        .collect();

    let (gamma, gamma_inv) = build_dft_pair(harmonics);
    let omega = build_omega_block(harmonics, w);

    // Ḡ = G ⊗ I_N and C̄ = C ⊗ I_N
    let g_bar = kronecker_identity(&system.g, n);
    let c_bar = kronecker_identity(&system.c, n);

    // Ω̄ = I_M ⊗ Ω
    let mut omega_bar = DMatrix::zeros(dim, dim);
    for unknown in 0..unknowns {
        omega_bar
            .view_mut((unknown * n, unknown * n), (n, n))
            .copy_from(&omega);
    }

    // B̄ from independent sources
    let mut b_bar = DVector::zeros(dim);
    for term in &system.sources {
        let offset = term.row * n;
        match term.waveform {
            Waveform::Dc(value) => b_bar[offset] += term.sign * value,
            Waveform::Cos {
                amplitude,
                frequency: source_frequency,
            } => {
                if amplitude == 0.0 {
                    continue;
                }
                let k = harmonic_index(
                    circuit,
                    term.element,
                    source_frequency,
                    frequency,
                    harmonics,
                )?;
                b_bar[offset + 2 * k - 1] += term.sign * amplitude;
            }
            Waveform::Sin {
                amplitude,
                frequency: source_frequency,
            } => {
                if amplitude == 0.0 {
                    continue;
                }
                let k = harmonic_index(
                    circuit,
                    term.element,
                    source_frequency,
                    frequency,
                    harmonics,
                )?;
                b_bar[offset + 2 * k] += term.sign * amplitude;
            }
        }
    }

    let layout = system.layout.clone();

    Ok(HbSystem {
        g_bar,
        c_bar,
        omega_bar,
        b_bar,
        frequency,
        harmonics,
        layout,
        system,
        omega,
        gamma,
        gamma_inv,
        times,
    })
}

/// solve the periodic steady-state equation `Ḡ X̄ + Ω̄ C̄ X̄ + F̄(X̄) = B̄`
///
/// # Panics
///
/// if `frequency` is not positive and finite, or `harmonics == 0`
pub fn solve_hb(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
) -> Result<HbSolution, HbError> {
    solve_hb_with(circuit, frequency, harmonics, &HbOptions::default())
}

/// `solve_hb` with explicit Newton options for nonlinear circuits
///
/// # Panics
///
/// as `solve_hb`
pub fn solve_hb_with(
    circuit: &Circuit,
    frequency: f64,
    harmonics: usize,
    options: &HbOptions,
) -> Result<HbSolution, HbError> {
    let hb = assemble_hb(circuit, frequency, harmonics)?;
    solve_hb_system(circuit, &hb, options)
}

/// solve an already-assembled `HbSystem` (avoids re-assembling when `--dump-hb`
/// already built it)
pub fn solve_hb_system(
    circuit: &Circuit,
    hb: &HbSystem,
    options: &HbOptions,
) -> Result<HbSolution, HbError> {
    let _span = tracing::debug_span!(
        "solve_hb",
        unknowns = hb.layout.len(),
        frequency = hb.frequency,
        harmonics = hb.harmonics
    )
    .entered();

    let (x_bar, method) = if hb.is_linear() {
        (solve_linear_hb(hb)?, HbMethod::Linear)
    } else {
        let method = solve_nonlinear_hb(hb, &options.newton)?;
        let x_bar = method
            .final_newton()
            .expect("nonlinear HB ends with a Newton solution")
            .x
            .clone();
        (x_bar, method)
    };

    let states = hb.to_time_domain(&x_bar);
    let element_currents = hb_element_currents(circuit, hb, &x_bar, &states);

    tracing::debug!(
        samples = hb.times.len(),
        nonlinear = !matches!(method, HbMethod::Linear),
        "solved harmonic balance"
    );

    Ok(HbSolution {
        layout: hb.layout.clone(),
        frequency: hb.frequency,
        harmonics: hb.harmonics,
        x_bar,
        times: hb.times.clone(),
        states,
        element_currents,
        method,
    })
}

/// decoupled linear HB: solve `k = 0` (`M × M`) and each `k = 1..=H` (`2M × 2M`)
fn solve_linear_hb(hb: &HbSystem) -> Result<DVector<f64>, HbError> {
    let unknowns = hb.layout.len();
    let n = hb.samples();
    let mut x_bar = DVector::zeros(unknowns * n);

    if unknowns == 0 {
        return Ok(x_bar);
    }

    // DC (k = 0): G x_0 = b_0
    let mut b0 = DVector::zeros(unknowns);
    for i in 0..unknowns {
        b0[i] = hb.b_bar[i * n];
    }
    let x0 = solve_linear(&hb.system.g, &b0).map_err(|source| HbError::Singular {
        harmonic: 0,
        source,
    })?;
    for i in 0..unknowns {
        x_bar[i * n] = x0[i];
    }

    // Harmonics k = 1..=H:
    // [  G     kω C ] [ a_k ] = [ b_{cos,k} ]
    // [ -kω C   G   ] [ b_k ]   [ b_{sin,k} ]
    let w = TAU * hb.frequency;
    let mut block = DMatrix::zeros(2 * unknowns, 2 * unknowns);
    let mut rhs = DVector::zeros(2 * unknowns);

    for k in 1..=hb.harmonics {
        let kw = (k as f64) * w;
        let kwc = &hb.system.c * kw;

        block
            .view_mut((0, 0), (unknowns, unknowns))
            .copy_from(&hb.system.g);
        block
            .view_mut((unknowns, unknowns), (unknowns, unknowns))
            .copy_from(&hb.system.g);
        block
            .view_mut((0, unknowns), (unknowns, unknowns))
            .copy_from(&kwc);
        block
            .view_mut((unknowns, 0), (unknowns, unknowns))
            .copy_from(&(-kwc));

        for i in 0..unknowns {
            rhs[i] = hb.b_bar[i * n + 2 * k - 1];
            rhs[unknowns + i] = hb.b_bar[i * n + 2 * k];
        }

        let sol = solve_linear(&block, &rhs).map_err(|source| HbError::Singular {
            harmonic: k,
            source,
        })?;

        for i in 0..unknowns {
            x_bar[i * n + 2 * k - 1] = sol[i];
            x_bar[i * n + 2 * k] = sol[unknowns + i];
        }
    }

    Ok(x_bar)
}

/// nonlinear HB: direct Newton from `X̄ = 0`, then source stepping `λ B̄` if needed
fn solve_nonlinear_hb(hb: &HbSystem, options: &NewtonOptions) -> Result<HbMethod, HbError> {
    let n = hb.samples();
    let dim = hb.layout.len() * n;
    let a = hb.linear_matrix();
    let zero = DVector::zeros(dim);

    let mut voltage_unknown = Vec::with_capacity(dim);
    for unknown in hb.layout.unknowns() {
        let is_voltage = matches!(unknown.kind, UnknownKind::NodeVoltage(_));
        voltage_unknown.extend(std::iter::repeat_n(is_voltage, n));
    }

    let solve_at = |scale: f64, initial: &DVector<f64>| {
        let r = &hb.b_bar * scale;
        solve_newton_system(
            &a,
            &r,
            initial,
            &voltage_unknown,
            options,
            |x_bar| hb.f_bar(x_bar),
            |x_bar| hb.df_bar_dx_bar(x_bar),
        )
    };

    let direct = match solve_at(1.0, &zero) {
        Ok(solution) => return Ok(HbMethod::Newton(solution)),
        Err(error) => error,
    };

    tracing::debug!(%direct, "direct HB Newton failed; stepping the sources");

    let off = NewtonSolution {
        x: zero,
        iterations: Vec::new(),
        jacobian: a.clone(),
    };

    match advance(0.0, 1.0, off, &SOURCE_STEPPING, |_, to, state| {
        solve_at(to, &state.x)
    }) {
        Ok(stepping) => Ok(HbMethod::SourceStepping { direct, stepping }),
        Err(stepping) => Err(HbError::SourceStepping(Box::new(SourceSteppingFailure {
            direct,
            stepping,
        }))),
    }
}

/// element currents at every DFT sample point
///
/// capacitors use their exact frequency-domain derivative `Ī_C = C · Ω · V̄_C`
/// transformed to time via `Γ⁻¹`
fn hb_element_currents(
    circuit: &Circuit,
    hb: &HbSystem,
    x_bar: &DVector<f64>,
    states: &[DVector<f64>],
) -> Vec<(ElementId, Vec<f64>)> {
    let n = hb.samples();
    let layout = &hb.layout;

    let node_bar = |node: NodeId| -> DVector<f64> {
        if node.is_ground() {
            DVector::zeros(n)
        } else {
            let idx = layout
                .node_index(node)
                .expect("non-ground node must have a layout index");
            x_bar.rows(idx * n, n).into_owned()
        }
    };

    circuit
        .elements()
        .iter()
        .map(|element| {
            let current = match element.kind {
                ElementKind::Capacitor { capacitance } => {
                    let v_bar = node_bar(element.positive) - node_bar(element.negative);
                    let i_bar = (&hb.omega * v_bar) * capacitance;
                    let i_time = &hb.gamma_inv * i_bar;
                    i_time.iter().copied().collect()
                }
                ElementKind::CurrentSource { waveform } => {
                    hb.times.iter().map(|&t| waveform.value_at(t)).collect()
                }
                _ => (0..states.len())
                    .map(|sample| dc_element_current(element, layout, &states[sample]))
                    .collect(),
            };
            (element.id, current)
        })
        .collect()
}

fn build_dft_pair(harmonics: usize) -> (DMatrix<f64>, DMatrix<f64>) {
    let n = 2 * harmonics + 1;
    let inv_n = 1.0 / (n as f64);
    let two_inv_n = 2.0 * inv_n;

    let mut gamma = DMatrix::zeros(n, n);
    let mut gamma_inv = DMatrix::zeros(n, n);

    for sample in 0..n {
        gamma_inv[(sample, 0)] = 1.0;
        gamma[(0, sample)] = inv_n;
        for k in 1..=harmonics {
            let angle = TAU * (k as f64) * (sample as f64) * inv_n;
            let (sin_val, cos_val) = angle.sin_cos();
            gamma_inv[(sample, 2 * k - 1)] = cos_val;
            gamma_inv[(sample, 2 * k)] = sin_val;
            gamma[(2 * k - 1, sample)] = two_inv_n * cos_val;
            gamma[(2 * k, sample)] = two_inv_n * sin_val;
        }
    }

    (gamma, gamma_inv)
}

fn build_omega_block(harmonics: usize, w: f64) -> DMatrix<f64> {
    let n = 2 * harmonics + 1;
    let mut omega = DMatrix::zeros(n, n);
    for k in 1..=harmonics {
        let kw = (k as f64) * w;
        omega[(2 * k - 1, 2 * k)] = kw;
        omega[(2 * k, 2 * k - 1)] = -kw;
    }
    omega
}

/// `matrix ⊗ I_n`
fn kronecker_identity(matrix: &DMatrix<f64>, n: usize) -> DMatrix<f64> {
    let (rows, cols) = matrix.shape();
    let mut out = DMatrix::zeros(rows * n, cols * n);
    for r in 0..rows {
        for c in 0..cols {
            let value = matrix[(r, c)];
            if value == 0.0 {
                continue;
            }
            for k in 0..n {
                out[(r * n + k, c * n + k)] = value;
            }
        }
    }
    out
}

fn harmonic_index(
    circuit: &Circuit,
    element: ElementId,
    source_frequency: f64,
    fundamental: f64,
    max_harmonics: usize,
) -> Result<usize, HbError> {
    let name = circuit
        .element(element)
        .map_or_else(String::new, |el| el.name.clone());
    let ratio = source_frequency / fundamental;
    let nearest = ratio.round();

    if nearest < 1.0 || (ratio - nearest).abs() > FREQ_TOLERANCE * nearest {
        return Err(HbError::IncommensurateFrequency {
            element,
            name,
            source_frequency,
            fundamental,
        });
    }

    let harmonic = nearest as usize;
    if harmonic > max_harmonics {
        return Err(HbError::HarmonicOutOfRange {
            element,
            name,
            harmonic,
            max_harmonics,
        });
    }

    Ok(harmonic)
}

fn hb_labels(layout: &UnknownLayout, harmonics: usize) -> Vec<String> {
    let n = 2 * harmonics + 1;
    let mut labels = Vec::with_capacity(layout.len() * n);
    for unknown in layout.unknowns() {
        labels.push(format!("{}[DC]", unknown.label));
        for k in 1..=harmonics {
            labels.push(format!("{}[cos {k}]", unknown.label));
            labels.push(format!("{}[sin {k}]", unknown.label));
        }
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dft_pair_is_exact_orthogonal_inverse() {
        for harmonics in [1, 3, 10, 20] {
            let n = 2 * harmonics + 1;
            let (gamma, gamma_inv) = build_dft_pair(harmonics);
            let product = &gamma * &gamma_inv;
            let identity = DMatrix::<f64>::identity(n, n);
            let max_err = (product - identity).amax();
            assert!(
                max_err < 1e-13,
                "H={harmonics}: max |Γ Γ⁻¹ - I| = {max_err:e}"
            );
        }
    }

    #[test]
    fn omega_block_differentiates_cos_and_sin() {
        let w = TAU * 1000.0;
        let omega = build_omega_block(3, w);
        // [a0, a1, b1, a2, b2, a3, b3] = [5, 2, 3, 0, -1, 4, 0]
        let x = DVector::from_vec(vec![5.0, 2.0, 3.0, 0.0, -1.0, 4.0, 0.0]);
        let dx = &omega * &x;
        // d/dt: [0, +w*3, -w*2, +2w*(-1), -2w*0, +3w*0, -3w*4]
        let expected =
            DVector::from_vec(vec![0.0, 3.0 * w, -2.0 * w, -2.0 * w, 0.0, 0.0, -12.0 * w]);
        assert!((dx - expected).amax() < 1e-10);
    }
}
