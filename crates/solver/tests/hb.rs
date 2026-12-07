use std::f64::consts::TAU;

use ferrispice_circuit::compile;
use ferrispice_netlist::parse;
use ferrispice_solver::{
    HbError, HbMethod, HbOptions, NewtonOptions, assemble_hb, solve_hb, solve_hb_with,
    solve_transient,
};

const DELIVERABLE_4: &str = "* diode-RC parallel circuit (Deliverable 4)
I1 0 1 COS 10m 1kHz
D1 1 0 1e-14
R1 1 0 1k
C1 1 0 1u
.hb 1kHz 20
.end
";

fn assert_close(actual: f64, expected: f64, tolerance: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: expected {expected}, got {actual} (diff {:e} > {tolerance:e})",
        (actual - expected).abs()
    );
}

#[test]
fn assembled_hb_system_matches_kronecker_definitions() {
    let circuit = compile(&parse(DELIVERABLE_4).unwrap()).unwrap();
    let hb = assemble_hb(&circuit, 1000.0, 3).unwrap();

    assert_eq!(hb.samples(), 7);
    assert_eq!(hb.g_bar.shape(), (7, 7));
    assert_eq!(hb.c_bar.shape(), (7, 7));
    assert_eq!(hb.b_bar.len(), 7);
    assert_eq!(
        hb.labels(),
        [
            "V(1)[DC]",
            "V(1)[cos 1]",
            "V(1)[sin 1]",
            "V(1)[cos 2]",
            "V(1)[sin 2]",
            "V(1)[cos 3]",
            "V(1)[sin 3]",
        ]
    );

    // C̄ = C ⊗ Ω bakes ±kωC directly into the harmonic pairs
    let w = TAU * 1000.0;
    assert_close(hb.c_bar[(0, 0)], 0.0, 1e-15, "C_bar[DC, DC]");
    for k in 1..=3 {
        let kwc = (k as f64) * w * 1e-6;
        assert_close(hb.c_bar[(2 * k - 1, 2 * k)], kwc, 1e-15, "C_bar[cos, sin]");
        assert_close(hb.c_bar[(2 * k, 2 * k - 1)], -kwc, 1e-15, "C_bar[sin, cos]");
    }
    assert!((hb.linear_matrix() - (&hb.g_bar + &hb.c_bar)).amax() < 1e-15);

    // I1 0 1 COS 10m 1kHz injects +10 mA into node 1 at cos(1)
    assert_close(hb.b_bar[1], 10e-3, 1e-15, "B_bar[cos 1]");
    assert_close(hb.b_bar[0], 0.0, 1e-15, "B_bar[DC]");
}

#[test]
fn linear_rc_lowpass_matches_exact_phasor_response() {
    // Vin = 2 cos(2π·1000t) + 0, R = 1k, C = 1u => ωRC = 2π
    let text = "RC lowpass
Vin in 0 COS 2 1kHz
R1 in out 1k
C1 out 0 1u
.hb 1kHz 3
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    let solution = solve_hb(&circuit, 1000.0, 3).unwrap();

    assert_eq!(solution.method(), &HbMethod::Linear);
    assert_eq!(solution.newton_iterations(), 0);

    let out = circuit.find_node("out").unwrap();
    let spectrum = solution.node_spectrum(out).unwrap();
    let wrc = TAU * 1000.0 * 1000.0 * 1e-6;
    let denom = 1.0 + wrc * wrc;
    let expected_cos = 2.0 / denom;
    let expected_sin = 2.0 * wrc / denom;
    let expected_mag = 2.0 / denom.sqrt();
    let expected_phase = -wrc.atan();

    assert_close(spectrum.dc, 0.0, 1e-12, "DC");
    assert_close(spectrum.harmonics[0].cos, expected_cos, 1e-12, "H1 cos");
    assert_close(spectrum.harmonics[0].sin, expected_sin, 1e-12, "H1 sin");
    assert_close(
        spectrum.harmonics[0].magnitude,
        expected_mag,
        1e-12,
        "H1 mag",
    );
    assert_close(
        spectrum.harmonics[0].phase,
        expected_phase,
        1e-12,
        "H1 phase",
    );
    // Higher harmonics are identically zero in a linear circuit
    for h in &spectrum.harmonics[1..] {
        assert_close(h.magnitude, 0.0, 1e-12, "higher harmonic");
    }

    // KCL at out: I(R1) == I(C1) at every sample point
    let ir = solution
        .element_current(circuit.find_element("R1").unwrap())
        .unwrap();
    let ic = solution
        .element_current(circuit.find_element("C1").unwrap())
        .unwrap();
    for (i, (&r_curr, &c_curr)) in ir.iter().zip(&ic).enumerate() {
        assert_close(r_curr, c_curr, 1e-12, &format!("KCL at sample {i}"));
    }
}

#[test]
fn linear_rl_circuit_respects_inductor_sign_convention() {
    // Vin = 1 cos(2π·100t), R = 10, L = 10mH => ωL = 2π
    let text = "RL cosine
Vin in 0 COS 1 100Hz
R1 in mid 10
L1 mid 0 10mH
.hb 100Hz 3
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    let solution = solve_hb(&circuit, 100.0, 3).unwrap();

    let w = TAU * 100.0;
    let r = 10.0;
    let wl = w * 10e-3;
    // I(L1) = 1 / (R + jωL) = (R - jωL) / (R² + (ωL)²)
    // In cos/sin basis: Re cos(ωt) - Im sin(ωt) => a1 = R / Z², b1 = ωL / Z²
    let z2 = r * r + wl * wl;
    let l1 = circuit.find_element("L1").unwrap();
    let idx = solution.layout().branch_index(l1).unwrap();
    let spectrum = solution.unknown_spectrum(idx);

    assert_close(spectrum.dc, 0.0, 1e-12, "I(L1) DC");
    assert_close(spectrum.harmonics[0].cos, r / z2, 1e-12, "I(L1) cos");
    assert_close(spectrum.harmonics[0].sin, wl / z2, 1e-12, "I(L1) sin");
}

#[test]
fn multi_harmonic_linear_circuit_satisfies_superposition() {
    // Parallel current sources at DC (1 mA), f0 (2 mA cos), and 3*f0 (3 mA sin)
    let text = "Multi-harmonic
I0 0 n1 DC 1m
I1 0 n1 COS 2m 1kHz
I3 0 n1 SIN 3m 3kHz
R1 n1 0 1k
C1 n1 0 0.1u
.hb 1kHz 3
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    let solution = solve_hb(&circuit, 1000.0, 3).unwrap();
    let n1 = circuit.find_node("n1").unwrap();
    let spectrum = solution.node_spectrum(n1).unwrap();

    // DC: 1 mA * 1 kΩ = 1 V
    assert_close(spectrum.dc, 1.0, 1e-12, "DC");

    // k = 1: I = 2 mA cos, Y = 1/R + jωC
    let g = 1e-3;
    let wc1 = TAU * 1000.0 * 0.1e-6;
    let y1_sq = g * g + wc1 * wc1;
    assert_close(spectrum.harmonics[0].cos, 2e-3 * g / y1_sq, 1e-12, "H1 cos");
    assert_close(
        spectrum.harmonics[0].sin,
        2e-3 * wc1 / y1_sq,
        1e-12,
        "H1 sin",
    );

    // k = 2: zero
    assert_close(spectrum.harmonics[1].magnitude, 0.0, 1e-12, "H2 mag");

    // k = 3: I = 3 mA sin => b_3 = 3 mA => a_3 = -3e-3 * (3ωC) / |Y3|², b_3 = 3e-3 * g / |Y3|²
    let wc3 = 3.0 * wc1;
    let y3_sq = g * g + wc3 * wc3;
    assert_close(
        spectrum.harmonics[2].cos,
        -3e-3 * wc3 / y3_sq,
        1e-12,
        "H3 cos",
    );
    assert_close(spectrum.harmonics[2].sin, 3e-3 * g / y3_sq, 1e-12, "H3 sin");
}

#[test]
fn rejects_incommensurate_out_of_range_and_singular_harmonics() {
    // 1.5 kHz is not an integer multiple of 1 kHz
    let text = "Incommensurate
I1 0 1 COS 1m 1.5kHz
R1 1 0 1k
.hb 1kHz 5
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    assert!(matches!(
        solve_hb(&circuit, 1000.0, 5).unwrap_err(),
        HbError::IncommensurateFrequency {
            source_frequency,
            fundamental,
            ..
        } if (source_frequency - 1500.0).abs() < 1e-9 && (fundamental - 1000.0).abs() < 1e-9
    ));

    // 5 kHz exceeds H = 3 at f0 = 1 kHz
    let text = "Out of range
I1 0 1 SIN 1m 5kHz
R1 1 0 1k
.hb 1kHz 3
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    assert!(matches!(
        solve_hb(&circuit, 1000.0, 3).unwrap_err(),
        HbError::HarmonicOutOfRange {
            harmonic: 5,
            max_harmonics: 3,
            ..
        }
    ));

    // Capacitor-only node is singular at DC (harmonic 0)
    let text = "Floating cap
I1 0 1 COS 1m 1kHz
C1 1 0 1u
.hb 1kHz 3
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();
    assert!(matches!(
        solve_hb(&circuit, 1000.0, 3).unwrap_err(),
        HbError::Singular { harmonic: 0, .. }
    ));
}

#[test]
fn deliverable_4_matches_reference_values_and_satisfies_hb_residual() {
    let circuit = compile(&parse(DELIVERABLE_4).unwrap()).unwrap();
    let hb = assemble_hb(&circuit, 1000.0, 20).unwrap();
    let solution = solve_hb(&circuit, 1000.0, 20).unwrap();

    assert!(solution.is_nonlinear());
    assert_eq!(solution.times().len(), 41);

    // Frequency-domain residual ‖(Ḡ + C̄) X̄ + F̄(X̄) - B̄‖_∞
    let residual =
        hb.linear_matrix() * solution.x_bar() + hb.f_bar(solution.x_bar()).unwrap() - &hb.b_bar;
    assert!(
        residual.amax() < 1e-11,
        "HB residual too large: {:e}",
        residual.amax()
    );

    let n1 = circuit.find_node("1").unwrap();
    let v1 = solution.node_voltage(n1).unwrap();

    // Reference points from independent Python HB solver (Is = 1e-14, Vt = 0.025, H = 20)
    for (sample, expected) in [
        (0, -0.195986),
        (5, 0.684208),
        (10, 0.625280),
        (20, -0.869252),
        (29, -2.156651),
        (40, -0.448725),
    ] {
        assert_close(v1[sample], expected, 1e-5, &format!("V(1) sample {sample}"));
    }

    let spectrum = solution.node_spectrum(n1).unwrap();
    assert_close(spectrum.dc, -0.654801, 1e-5, "DC");
    assert_close(spectrum.harmonics[0].magnitude, 1.465482, 1e-5, "|H1|");
    assert_close(spectrum.harmonics[1].magnitude, 0.091364, 1e-5, "|H2|");
    assert_close(spectrum.harmonics[2].magnitude, 0.051871, 1e-5, "|H3|");

    // Time-domain KCL at node 1: I(D1) + I(R1) + I(C1) == I(I1) at every sample
    let i_src = solution
        .element_current(circuit.find_element("I1").unwrap())
        .unwrap();
    let i_d = solution
        .element_current(circuit.find_element("D1").unwrap())
        .unwrap();
    let i_r = solution
        .element_current(circuit.find_element("R1").unwrap())
        .unwrap();
    let i_c = solution
        .element_current(circuit.find_element("C1").unwrap())
        .unwrap();
    for sample in 0..41 {
        let kcl = i_d[sample] + i_r[sample] + i_c[sample] - i_src[sample];
        assert_close(kcl, 0.0, 1e-10, &format!("time-domain KCL sample {sample}"));
    }
}

#[test]
fn deliverable_4_agrees_with_steady_state_backward_euler() {
    let circuit = compile(&parse(DELIVERABLE_4).unwrap()).unwrap();
    let n1 = circuit.find_node("1").unwrap();

    // Run Backward Euler for 15 periods (15 ms) at h = 1 us so transients decay (τ = RC = 1 ms)
    let transient = solve_transient(&circuit, 15e-3, 1e-6).unwrap();
    let times = transient.times();
    let be_v1 = transient.node_voltage(n1).unwrap();

    let hb20 = solve_hb(&circuit, 1000.0, 20).unwrap();
    let hb30 = solve_hb(&circuit, 1000.0, 30).unwrap();

    let max_diff = |hb: &ferrispice_solver::HbSolution| -> f64 {
        times
            .iter()
            .zip(&be_v1)
            .filter(|&(&t, _)| t >= 14e-3 - 1e-12)
            .map(|(&t, &v_be)| (hb.node_voltage_at(n1, t).unwrap() - v_be).abs())
            .fold(0.0_f64, f64::max)
    };

    let err20 = max_diff(&hb20);
    let err30 = max_diff(&hb30);
    assert!(
        err20 < 12e-3,
        "H=20 max difference vs steady-state BE was {err20:.6} V"
    );
    assert!(
        err30 < err20,
        "H=30 error ({err30:.6} V) should improve on H=20 ({err20:.6} V)"
    );
}

#[test]
fn nonlinear_hb_falls_back_to_source_stepping_when_direct_newton_fails() {
    let circuit = compile(&parse(DELIVERABLE_4).unwrap()).unwrap();
    // Force direct Newton to fail with a tight iteration limit so source stepping runs
    let options = HbOptions {
        newton: NewtonOptions {
            max_iterations: 20,
            ..NewtonOptions::default()
        },
    };
    let solution = solve_hb_with(&circuit, 1000.0, 10, &options).unwrap();
    assert!(
        matches!(solution.method(), HbMethod::SourceStepping { .. }),
        "expected source stepping, got {:?}",
        solution.method()
    );

    let direct = solve_hb(&circuit, 1000.0, 10).unwrap();
    let diff = (solution.x_bar() - direct.x_bar()).amax();
    assert!(diff < 1e-8, "source-stepped HB differed by {diff:e}");
}
