use std::path::Path;

use ferrispice_circuit::{Circuit, ElementKind, Waveform};
use ferrispice_mna::{MnaSystem, NonlinearDevice, TermSign, UnknownKind, UnknownLayout};
use ferrispice_solver::{
    DcMethod, DcSolution, HbMethod, HbSolution, HbSystem, NewtonError, NewtonIteration,
    NewtonSolution, SourceSteppingFailure, StepAttempt, TransientSolution,
};
use miette::{IntoDiagnostic, WrapErr};
use nalgebra::{DMatrix, DVector};
use unicode_width::UnicodeWidthStr;

/// significant digits for printed quantities and matrix entries.
const SIGNIFICANT_DIGITS: i32 = 6;

/// magnitudes below this print as zero, matching the solver's absolute residual tolerance
const ZERO_THRESHOLD: f64 = 1e-12;

pub(crate) fn print_validation(circuit: &Circuit, layout: &UnknownLayout) {
    let diodes = circuit
        .elements()
        .iter()
        .filter(|element| matches!(element.kind, ElementKind::Diode { .. }))
        .count();
    let nonlinear = match diodes {
        0 => String::new(),
        1 => " (1 diode)".to_owned(),
        count => format!(" ({count} diodes)"),
    };

    println!("{}", circuit.title());
    println!(
        "validated circuit: {} non-ground nodes, {} elements{nonlinear}, {} unknowns",
        circuit.non_ground_nodes().count(),
        circuit.elements().len(),
        layout.len(),
    );
    println!(
        "no analysis requested; add .dc for DC, .tran tstop tstep for transient, or \
         .hb frequency [harmonics] for harmonic balance"
    );
}

pub(crate) fn print_solution(circuit: &Circuit, solution: &DcSolution) -> miette::Result<()> {
    let layout = solution.layout();
    let width = layout.labels().map(str::len).max().unwrap_or(0);

    let mut lines = vec![circuit.title().to_owned()];

    if !solution.unknowns().is_empty() {
        lines.push(String::new());
    }

    for (unknown, &value) in layout.unknowns().iter().zip(solution.unknowns().iter()) {
        let unit = match unknown.kind {
            UnknownKind::NodeVoltage(_) => "V",
            UnknownKind::BranchCurrent(_) => "A",
        };

        lines.push(format!(
            "{:<width$} = {} {unit}",
            unknown.label,
            number(value)
        ));
    }

    let title = match solution.method() {
        DcMethod::Linear => "linear DC analysis",
        DcMethod::Newton(_) | DcMethod::SourceStepping { .. } => {
            lines.push(String::new());
            lines.push(convergence_summary(solution));
            "nonlinear DC analysis"
        }
    };

    print_panel(title, &lines.join("\n"))
}

/// a transient analysis summarized: the time grid, how each step was solved,
/// and each unknown's range; the waveforms themselves go to files
pub(crate) fn print_transient(
    circuit: &Circuit,
    solution: &TransientSolution,
    stop: f64,
    step: f64,
    written: &[&Path],
) -> miette::Result<()> {
    let stats = solution.stats();
    let plural =
        |count: usize, word: &str| format!("{count} {word}{}", if count == 1 { "" } else { "s" });

    let mut lines = vec![
        circuit.title().to_owned(),
        String::new(),
        format!(
            "0 s to {}, step {}, {}",
            seconds(stop),
            seconds(step),
            plural(solution.times().len(), "point")
        ),
        "initial state: DC operating point".to_owned(),
    ];

    if solution.operating_point().is_nonlinear() {
        lines.push(format!(
            "{} Newton iteration{} over {} (max {} per step)",
            thousands(stats.newton_iterations),
            if stats.newton_iterations == 1 {
                ""
            } else {
                "s"
            },
            plural(stats.steps, "step"),
            stats.max_step_iterations,
        ));
        if stats.subdivided_steps > 0 {
            lines.push(format!(
                "Newton failed on {}, which were subdivided: {} accepted, {} rejected",
                plural(stats.subdivided_steps, "whole step"),
                plural(stats.substeps, "intermediate point"),
                stats.rejected_substeps,
            ));
        }
    } else {
        lines.push(match stats.factorizations {
            1 => "linear: G + C/h factored once".to_owned(),
            count => format!("linear: G + C/h factored {count} times, once per step size"),
        });
    }

    let rows: Vec<[String; 4]> = solution
        .columns()
        .map(|(unknown, values)| {
            let unit = match unknown.kind {
                UnknownKind::NodeVoltage(_) => "V",
                UnknownKind::BranchCurrent(_) => "A",
            };
            let minimum = values.iter().copied().fold(f64::INFINITY, f64::min);
            let maximum = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let last = values.last().copied().unwrap_or(0.0);
            [
                unknown.label.clone(),
                format!("{} {unit}", number(minimum)),
                format!("{} {unit}", number(maximum)),
                format!("{} {unit}", number(last)),
            ]
        })
        .collect();

    if !rows.is_empty() {
        let header = [
            String::new(),
            "min".to_owned(),
            "max".to_owned(),
            "final".to_owned(),
        ];
        let widths: Vec<_> = (0..4)
            .map(|column| {
                rows.iter()
                    .chain([&header])
                    .map(|row| text_width(&row[column]))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        lines.push(String::new());
        for row in [&header].into_iter().chain(&rows) {
            let cells: Vec<_> = row
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    let padding = " ".repeat(widths[column] - text_width(cell));
                    if column == 0 {
                        format!("{cell}{padding}")
                    } else {
                        format!("{padding}{cell}")
                    }
                })
                .collect();
            lines.push(cells.join("  ").trim_end().to_owned());
        }
    }

    if !written.is_empty() {
        lines.push(String::new());
        lines.extend(
            written
                .iter()
                .map(|path| format!("wrote {}", path.display())),
        );
    }

    print_panel("transient analysis (backward Euler)", &lines.join("\n"))
}

/// a harmonic balance summary: fundamental frequency, harmonic count, solver
/// statistics, DC / |H1| / min / max per unknown, and written files
pub(crate) fn print_hb(
    circuit: &Circuit,
    solution: &HbSolution,
    written: &[&Path],
) -> miette::Result<()> {
    let plural =
        |count: usize, word: &str| format!("{count} {word}{}", if count == 1 { "" } else { "s" });

    let mut lines = vec![
        circuit.title().to_owned(),
        String::new(),
        format!(
            "f0 = {} (T = {}), {}, {}",
            frequency_text(solution.frequency()),
            seconds(solution.period()),
            plural(solution.harmonics(), "harmonic"),
            plural(solution.times().len(), "time sample"),
        ),
    ];

    lines.push(match solution.method() {
        HbMethod::Linear => format!(
            "linear: {} decoupled harmonic blocks",
            solution.harmonics() + 1
        ),
        HbMethod::Newton(_) => format!(
            "converged in {}",
            plural(solution.newton_iterations(), "Newton iteration")
        ),
        HbMethod::SourceStepping { stepping, .. } => format!(
            "converged with source stepping: {} accepted, {} rejected, {}",
            plural(stepping.accepted().count(), "step"),
            stepping.rejected(),
            plural(solution.newton_iterations(), "Newton iteration"),
        ),
    });

    let rows: Vec<[String; 5]> = solution
        .columns()
        .enumerate()
        .map(|(index, (unknown, values))| {
            let unit = match unknown.kind {
                UnknownKind::NodeVoltage(_) => "V",
                UnknownKind::BranchCurrent(_) => "A",
            };
            let spectrum = solution.unknown_spectrum(index);
            let h1 = spectrum
                .harmonics
                .first()
                .map_or(0.0, |component| component.magnitude);
            let minimum = values.iter().copied().fold(f64::INFINITY, f64::min);
            let maximum = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            [
                unknown.label.clone(),
                format!("{} {unit}", number(spectrum.dc)),
                format!("{} {unit}", number(h1)),
                format!("{} {unit}", number(minimum)),
                format!("{} {unit}", number(maximum)),
            ]
        })
        .collect();

    if !rows.is_empty() {
        let header = [
            String::new(),
            "DC".to_owned(),
            "|H1|".to_owned(),
            "min".to_owned(),
            "max".to_owned(),
        ];
        let widths: Vec<_> = (0..5)
            .map(|column| {
                rows.iter()
                    .chain([&header])
                    .map(|row| text_width(&row[column]))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        lines.push(String::new());
        for row in [&header].into_iter().chain(&rows) {
            let cells: Vec<_> = row
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    let padding = " ".repeat(widths[column] - text_width(cell));
                    if column == 0 {
                        format!("{cell}{padding}")
                    } else {
                        format!("{padding}{cell}")
                    }
                })
                .collect();
            lines.push(cells.join("  ").trim_end().to_owned());
        }
    }

    if !written.is_empty() {
        lines.push(String::new());
        lines.extend(
            written
                .iter()
                .map(|path| format!("wrote {}", path.display())),
        );
    }

    print_panel("harmonic balance analysis", &lines.join("\n"))
}

/// print `Ḡ`, `C̄`, `B̄`, and the harmonic unknown ordering `X̄` before solving
pub(crate) fn print_hb_system(hb: &HbSystem) -> miette::Result<()> {
    let labels = hb.labels();

    let mut unknowns = vec!["unknowns X̄:".to_owned()];
    for (index, label) in labels.iter().enumerate() {
        unknowns.push(format!("  [{index}] {label}"));
    }

    let b_bar = DMatrix::from_column_slice(hb.b_bar.len(), 1, hb.b_bar.as_slice());
    let equation = if hb.is_linear() {
        "Ḡ X̄ + C̄ X̄ = B̄"
    } else {
        "Ḡ X̄ + C̄ X̄ + F̄(X̄) = B̄"
    };

    let sections = [
        format!(
            "{equation}  (f0 = {}, H = {}, N = {})",
            frequency_text(hb.frequency),
            hb.harmonics,
            hb.samples()
        ),
        unknowns.join("\n"),
        format_matrix("Ḡ", &hb.g_bar, &labels, &labels),
        format_c_bar(hb, &labels),
        format_matrix("B̄", &b_bar, &labels, &["B̄".to_owned()]),
    ];

    print_panel("Harmonic balance system", &sections.join("\n\n"))
}

/// print `C̄` with each nonzero entry factored as `±ω(value)` alongside the
/// numeric angular frequency `ω = 2π·f0`
fn format_c_bar(hb: &HbSystem, labels: &[String]) -> String {
    let omega = std::f64::consts::TAU * hb.frequency;
    let header = format!("C̄ (ω = {} rad/s)", number(omega));
    let cells: Vec<Vec<String>> = hb
        .c_bar
        .row_iter()
        .map(|row| {
            row.iter()
                .map(|&value| {
                    if value == 0.0 {
                        "0".to_owned()
                    } else {
                        let coeff = value / omega;
                        let sign = if coeff < 0.0 { "-" } else { "" };
                        format!("{sign}ω({})", parameter(coeff.abs()))
                    }
                })
                .collect()
        })
        .collect();

    format_cell_matrix(&header, &cells, labels, labels)
}

/// print solved `X̄` (and `F̄(X̄*)` for nonlinear circuits) for `--dump-hb`
pub(crate) fn print_hb_solution_dump(hb: &HbSystem, solution: &HbSolution) -> miette::Result<()> {
    let labels = hb.labels();
    let x_bar = DMatrix::from_column_slice(solution.x_bar().len(), 1, solution.x_bar().as_slice());

    let mut sections = vec![format_matrix("X̄*", &x_bar, &labels, &["X̄*".to_owned()])];
    if !hb.is_linear() {
        let f_bar = hb
            .f_bar(solution.x_bar())
            .into_diagnostic()
            .wrap_err("could not evaluate F̄(X̄) at the harmonic balance solution")?;
        let f_bar = DMatrix::from_column_slice(f_bar.len(), 1, f_bar.as_slice());
        sections.push(format_matrix(
            "F̄(X̄*)",
            &f_bar,
            &labels,
            &["F̄(X̄*)".to_owned()],
        ));
    }

    print_panel("Harmonic balance vectors", &sections.join("\n\n"))
}

/// Newton-Raphson progress for a solved harmonic balance run
pub(crate) fn print_hb_trace(solution: &HbSolution) -> miette::Result<()> {
    let labels = solution.x_bar_labels();
    let body = match solution.method() {
        HbMethod::Linear => "linear circuit: solved by decoupled harmonic blocks; \
                             Newton-Raphson was not used"
            .to_owned(),
        HbMethod::Newton(newton) => [
            "direct Newton on (Ḡ + C̄) X̄ + F̄(X̄) = B̄, from X̄ = 0: converged".to_owned(),
            hb_newton_table(&labels, &newton.iterations),
        ]
        .join("\n"),
        HbMethod::SourceStepping { direct, stepping } => [
            hb_direct_failure(&labels, direct),
            hb_stepping_section(&labels, &stepping.attempts),
        ]
        .join("\n\n"),
    };

    print_panel("Harmonic balance Newton trace", &body)
}

/// Newton-Raphson progress up to a failed harmonic balance solve
pub(crate) fn print_failed_hb_trace(
    hb: &HbSystem,
    failure: &SourceSteppingFailure,
) -> miette::Result<()> {
    let labels = hb.labels();
    let body = [
        hb_direct_failure(&labels, &failure.direct),
        hb_stepping_section(&labels, &failure.stepping.attempts),
        format!(
            "source stepping stopped: the step fell to {} with B̄ scaled by {}",
            parameter(failure.stepping.step),
            parameter(failure.stepping.reached),
        ),
    ]
    .join("\n\n");

    print_panel("Harmonic balance Newton trace", &body)
}

fn hb_direct_failure(labels: &[String], error: &NewtonError) -> String {
    [
        format!("direct Newton from X̄ = 0: failed\n  {error}"),
        hb_newton_table(labels, &error.iterations),
    ]
    .join("\n")
}

fn hb_stepping_section(
    labels: &[String],
    attempts: &[StepAttempt<NewtonSolution, NewtonError>],
) -> String {
    let mut lines = vec![
        "source stepping: solve (Ḡ + C̄) X̄ + F̄(X̄) = λ B̄, ramping λ from 0 to 1".to_owned(),
        format!(
            "  {:>7}  {:>21}  {:>10}  {:<8}  {:>10}",
            "attempt", "λ from -> to", "step", "result", "iterations"
        ),
    ];

    for (index, attempt) in attempts.iter().enumerate() {
        let (result, iterations) = match &attempt.outcome {
            Ok(solution) => ("accepted", solution.iterations.len()),
            Err(error) => ("rejected", error.iterations.len()),
        };
        lines.push(format!(
            "  {:>7}  {:>21}  {:>10}  {result:<8}  {iterations:>10}",
            index + 1,
            format!("{} -> {}", parameter(attempt.from), parameter(attempt.to)),
            parameter(attempt.step()),
        ));
    }

    for (index, attempt) in attempts.iter().enumerate() {
        let (status, iterations) = match &attempt.outcome {
            Ok(solution) => ("accepted".to_owned(), &solution.iterations),
            Err(error) => (format!("rejected: {error}"), &error.iterations),
        };
        lines.push(String::new());
        lines.push(format!(
            "attempt {}, λ = {}: {status}",
            index + 1,
            parameter(attempt.to)
        ));
        lines.push(hb_newton_table(labels, iterations));
    }

    lines.join("\n")
}

fn hb_newton_table(labels: &[String], iterations: &[NewtonIteration]) -> String {
    if iterations.is_empty() {
        return "  (no completed iterations)".to_owned();
    }

    let header = ["iter", "Φ in", "max ΔX̄", "component", "Φ out"].map(str::to_owned);
    let rows: Vec<[String; 5]> = iterations
        .iter()
        .enumerate()
        .map(|(index, iteration)| {
            let (change, label) = iteration.worst_unknown.map_or((String::new(), "-"), |idx| {
                (
                    format!("{:.3e}", iteration.delta[idx]),
                    labels.get(idx).map_or("-", String::as_str),
                )
            });
            [
                (index + 1).to_string(),
                format!("{:.3e}", iteration.residual_in),
                change,
                label.to_owned(),
                format!("{:.3e}", iteration.residual),
            ]
        })
        .collect();

    let widths: Vec<_> = (0..5)
        .map(|column| {
            rows.iter()
                .map(|row| text_width(&row[column]))
                .chain([text_width(&header[column])])
                .max()
                .unwrap_or(0)
        })
        .collect();

    let format_row = |row: &[String; 5]| {
        let cells: Vec<_> = row
            .iter()
            .enumerate()
            .map(|(column, cell)| {
                let padding = " ".repeat(widths[column] - text_width(cell));
                if column == 3 {
                    format!("{cell}{padding}")
                } else {
                    format!("{padding}{cell}")
                }
            })
            .collect();
        format!("  {}", cells.join("  ").trim_end())
    };

    let mut lines = vec![format_row(&header)];
    lines.extend(rows.iter().map(format_row));
    lines.join("\n")
}

/// a frequency in Hz, with a prefix for readable kHz/MHz/GHz output
fn frequency_text(value: f64) -> String {
    let magnitude = value.abs();
    let (scale, unit) = if magnitude >= 1e9 {
        (1e-9, "GHz")
    } else if magnitude >= 1e6 {
        (1e-6, "MHz")
    } else if magnitude >= 1e3 {
        (1e-3, "kHz")
    } else {
        (1.0, "Hz")
    };
    format!("{} {unit}", number(value * scale))
}

/// a time in seconds, with a prefix that keeps small steps readable
fn seconds(value: f64) -> String {
    let magnitude = value.abs();
    let (scale, unit) = if magnitude == 0.0 || magnitude >= 1e-3 {
        (1.0, "s")
    } else if magnitude >= 1e-4 {
        (1e3, "ms")
    } else if magnitude >= 1e-7 {
        (1e6, "µs")
    } else {
        (1e9, "ns")
    };
    format!("{} {unit}", number(value * scale))
}

/// a count with comma-separated thousands
fn thousands(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// how Newton-Raphson reached the operating point
fn convergence_summary(solution: &DcSolution) -> String {
    let iterations = solution.newton_iterations();
    let plural =
        |count: usize, word: &str| format!("{count} {word}{}", if count == 1 { "" } else { "s" });

    match solution.method() {
        DcMethod::SourceStepping { stepping, .. } => format!(
            "converged with source stepping: {} accepted, {} rejected, {}",
            plural(stepping.accepted().count(), "step"),
            stepping.rejected(),
            plural(iterations, "Newton iteration"),
        ),
        _ => format!("converged in {}", plural(iterations, "Newton iteration")),
    }
}

/// diode columns beyond this are left out of the trace to keep it readable
const TRACED_DIODES: usize = 4;

/// what a Newton trace needs to label its columns
struct TraceContext<'a> {
    layout: &'a UnknownLayout,
    /// name and matrix indices of the anode and cathode of each diode
    diodes: Vec<(&'a str, Option<usize>, Option<usize>)>,
}

impl<'a> TraceContext<'a> {
    fn new(circuit: &'a Circuit, layout: &'a UnknownLayout) -> Self {
        let diodes = circuit
            .elements()
            .iter()
            .filter(|element| matches!(element.kind, ElementKind::Diode { .. }))
            .map(|element| {
                (
                    element.name.as_str(),
                    layout.node_index(element.positive),
                    layout.node_index(element.negative),
                )
            })
            .collect();

        Self { layout, diodes }
    }
}

/// Newton-Raphson progress for a solved circuit
pub(crate) fn print_trace(circuit: &Circuit, solution: &DcSolution) -> miette::Result<()> {
    let context = TraceContext::new(circuit, solution.layout());
    let body = match solution.method() {
        DcMethod::Linear => "linear circuit: solved directly by one LU factorization of G; \
                             Newton-Raphson was not used"
            .to_owned(),
        DcMethod::Newton(newton) => [
            "direct Newton on the full circuit, from x = 0: converged".to_owned(),
            newton_table(&context, &newton.iterations),
        ]
        .join("\n"),
        DcMethod::SourceStepping { direct, stepping } => [
            direct_failure(&context, direct),
            stepping_section(&context, &stepping.attempts),
        ]
        .join("\n\n"),
    };

    print_panel("Newton trace", &[TRACE_LEGEND, &body].join("\n\n"))
}

/// Newton-Raphson progress up to a failed nonlinear solve
pub(crate) fn print_failed_trace(
    circuit: &Circuit,
    failure: &SourceSteppingFailure,
) -> miette::Result<()> {
    let layout = UnknownLayout::new(circuit);
    let context = TraceContext::new(circuit, &layout);
    let body = [
        TRACE_LEGEND.to_owned(),
        direct_failure(&context, &failure.direct),
        stepping_section(&context, &failure.stepping.attempts),
        format!(
            "source stepping stopped: the step fell to {} with the sources scaled by {}",
            parameter(failure.stepping.step),
            parameter(failure.stepping.reached),
        ),
    ]
    .join("\n\n");

    print_panel("Newton trace", &body)
}

const TRACE_LEGEND: &str = "each iteration linearizes at x_k and solves J(x_k) Δx = -Φ(x_k)\n\
    vd: diode voltages at x_k, where f and J are evaluated\n\
    Φ in: max |Φ(x_k)|, the residual put into the solve\n\
    ΔV: the largest node-voltage change in Δx\n\
    Φ out: max |Φ(x_k + Δx)|, the next iteration's Φ in";

fn direct_failure(context: &TraceContext<'_>, error: &NewtonError) -> String {
    [
        format!("direct Newton on the full circuit, from x = 0: failed\n  {error}"),
        newton_table(context, &error.iterations),
    ]
    .join("\n")
}

/// a summary of every attempt, then each attempt's Newton iterations
fn stepping_section(
    context: &TraceContext<'_>,
    attempts: &[StepAttempt<NewtonSolution, NewtonError>],
) -> String {
    let mut lines = vec![
        "source stepping: solve G x + f(x) = λ b, ramping λ from 0 to 1".to_owned(),
        format!(
            "  {:>7}  {:>21}  {:>10}  {:<8}  {:>10}",
            "attempt", "λ from -> to", "step", "result", "iterations"
        ),
    ];

    for (index, attempt) in attempts.iter().enumerate() {
        let (result, iterations) = match &attempt.outcome {
            Ok(solution) => ("accepted", solution.iterations.len()),
            Err(error) => ("rejected", error.iterations.len()),
        };
        lines.push(format!(
            "  {:>7}  {:>21}  {:>10}  {result:<8}  {iterations:>10}",
            index + 1,
            format!("{} -> {}", parameter(attempt.from), parameter(attempt.to)),
            parameter(attempt.step()),
        ));
    }

    for (index, attempt) in attempts.iter().enumerate() {
        let (status, iterations) = match &attempt.outcome {
            Ok(solution) => ("accepted".to_owned(), &solution.iterations),
            Err(error) => (format!("rejected: {error}"), &error.iterations),
        };
        lines.push(String::new());
        lines.push(format!(
            "attempt {}, λ = {}: {status}",
            index + 1,
            parameter(attempt.to)
        ));
        lines.push(newton_table(context, iterations));
    }

    lines.join("\n")
}

/// one row per Newton iteration: the diode voltages it linearized at, the
/// residual it solved with, the largest node-voltage change, and the
/// residual it left for the next iteration
fn newton_table(context: &TraceContext<'_>, iterations: &[NewtonIteration]) -> String {
    if iterations.is_empty() {
        return "  (no completed iterations)".to_owned();
    }

    let unknowns = context.layout.unknowns();
    let diodes = &context.diodes[..context.diodes.len().min(TRACED_DIODES)];

    let mut header = vec!["iter".to_owned()];
    header.extend(diodes.iter().map(|(name, _, _)| format!("vd({name})")));
    header.extend(["Φ in", "ΔV", "node", "Φ out"].map(str::to_owned));

    let rows: Vec<Vec<String>> = iterations
        .iter()
        .enumerate()
        .map(|(index, iteration)| {
            let x = &iteration.linearized_at;
            let voltage = |node: Option<usize>| node.map_or(0.0, |node| x[node]);

            let mut row = vec![(index + 1).to_string()];
            row.extend(
                diodes
                    .iter()
                    .map(|&(_, anode, cathode)| number(voltage(anode) - voltage(cathode))),
            );

            // node voltages are what a reader can follow; a circuit without
            // any falls back to the unknown that limited convergence
            let changed = (0..unknowns.len())
                .filter(|&index| matches!(unknowns[index].kind, UnknownKind::NodeVoltage(_)))
                .max_by(|&a, &b| {
                    iteration.delta[a]
                        .abs()
                        .total_cmp(&iteration.delta[b].abs())
                })
                .or(iteration.worst_unknown);
            let (change, label) = changed.map_or((String::new(), "-"), |index| {
                (
                    format!("{:.3e}", iteration.delta[index]),
                    unknowns[index].label.as_str(),
                )
            });

            row.extend([
                format!("{:.3e}", iteration.residual_in),
                change,
                label.to_owned(),
                format!("{:.3e}", iteration.residual),
            ]);
            row
        })
        .collect();

    let widths: Vec<_> = (0..header.len())
        .map(|column| {
            rows.iter()
                .map(|row| text_width(&row[column]))
                .chain([text_width(&header[column])])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let node_column = header.len() - 2;
    let format_row = |row: &[String]| {
        let cells: Vec<_> = row
            .iter()
            .enumerate()
            .map(|(column, cell)| {
                let padding = " ".repeat(widths[column] - text_width(cell));
                if column == node_column {
                    format!("{cell}{padding}")
                } else {
                    format!("{padding}{cell}")
                }
            })
            .collect();
        format!("  {}", cells.join("  ").trim_end())
    };

    let mut lines = vec![format_row(&header)];
    lines.extend(rows.iter().map(|row| format_row(row)));
    if context.diodes.len() > diodes.len() {
        lines.push(format!(
            "  (vd shown for the first {} of {} diodes)",
            diodes.len(),
            context.diodes.len()
        ));
    }

    lines.join("\n")
}

/// source scales and step sizes, which can be far below the zero threshold
fn parameter(value: f64) -> String {
    if value != 0.0 && value.abs() < ZERO_THRESHOLD {
        format!("{value:.3e}")
    } else {
        number(value)
    }
}

/// `G x + C dx/dt + f(x) = b`, with rows labeled as KCL or branch equations.
pub(crate) fn print_mna(circuit: &Circuit, system: &MnaSystem) -> miette::Result<()> {
    let columns: Vec<_> = system.layout.labels().map(str::to_owned).collect();

    let rows = equation_labels(circuit, system);

    let mut unknowns = vec!["unknowns x:".to_owned()];

    for (index, (label, row)) in columns.iter().zip(&rows).enumerate() {
        unknowns.push(format!(
            "  [{index}] {label:<w$}  row: {row}",
            w = width(&columns)
        ));
    }

    let b = system.b();
    let b = DMatrix::from_column_slice(b.len(), 1, b.as_slice());
    // with time-varying sources the numeric `b` is only its value at t = 0
    let (equation, b_name) = if system.is_time_invariant() {
        ("G x + C dx/dt + f(x) = b", "b")
    } else {
        ("G x + C dx/dt + f(x) = b(t)", "b(0)")
    };
    let mut sections = vec![
        equation.to_owned(),
        unknowns.join("\n"),
        format_matrix("G", &system.g, &rows, &columns),
        format_matrix("C", &system.c, &rows, &columns),
        format_f(system, &rows),
        format_matrix(b_name, &b, &rows, &[b_name.to_owned()]),
    ];
    if !system.is_time_invariant() {
        sections.push(format_b(system, &rows));
    }
    let body = sections.join("\n\n");

    print_panel("MNA system", &body)
}

/// `f(x)` evaluated at the solved operating point; nothing for linear circuits
pub(crate) fn print_f_at_solution(
    circuit: &Circuit,
    system: &MnaSystem,
    solution: &DcSolution,
) -> miette::Result<()> {
    if system.is_linear() {
        return Ok(());
    }

    let f = system
        .f(solution.unknowns())
        .into_diagnostic()
        .wrap_err("could not evaluate f(x) at the operating point")?;
    let f = DMatrix::from_column_slice(f.len(), 1, f.as_slice());
    let rows = equation_labels(circuit, system);

    print_panel(
        "f(x) at the operating point",
        &format_matrix("f(x*)", &f, &rows, &["f(x*)".to_owned()]),
    )
}

/// `f(x)` symbolically: the signed device currents in each row, then each
/// device's equation in terms of the unknowns
fn format_f(system: &MnaSystem, rows: &[String]) -> String {
    if system.is_linear() {
        return "f(x) = 0".to_owned();
    }

    let terms: Vec<String> = system
        .describe_f()
        .iter()
        .map(|row| {
            if row.is_empty() {
                return "0".to_owned();
            }
            row.iter()
                .map(|term| {
                    let sign = match term.sign {
                        TermSign::Positive => '+',
                        TermSign::Negative => '-',
                    };
                    format!("{sign}id({})", term.name)
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();

    let row_width = width(rows);
    let mut output = "f(x):".to_owned();
    for (label, term) in rows.iter().zip(&terms) {
        output.push_str(&format!("\n  {label:<row_width$}  {term}"));
    }
    output.push('\n');

    for device in &system.nonlinear {
        match device {
            NonlinearDevice::Diode(diode) => {
                let voltage = |index: Option<usize>| {
                    index.map(|index| system.layout.unknowns()[index].label.clone())
                };
                let junction = match (voltage(diode.anode), voltage(diode.cathode)) {
                    (Some(anode), Some(cathode)) => format!("{anode} - {cathode}"),
                    (Some(anode), None) => anode,
                    (None, Some(cathode)) => format!("-{cathode}"),
                    (None, None) => "0".to_owned(),
                };
                // `number` would print Is as zero
                output.push_str(&format!(
                    "\nid({}) = {:e} * (exp(({junction}) / {}) - 1)",
                    diode.name,
                    diode.saturation_current,
                    number(diode.thermal_voltage),
                ));
            }
        }
    }

    output
}

/// `b(t)` symbolically: each row's source terms as functions of time
fn format_b(system: &MnaSystem, rows: &[String]) -> String {
    let mut terms = vec![Vec::new(); rows.len()];
    for term in &system.sources {
        terms[term.row].push(source_term(term.sign, &term.waveform));
    }

    let row_width = width(rows);
    let mut output = "b(t):".to_owned();
    for (label, row) in rows.iter().zip(&terms) {
        let mut expression = String::new();
        for (index, term) in row.iter().enumerate() {
            match (index, term.strip_prefix('-')) {
                (0, _) => expression.push_str(term),
                (_, Some(negated)) => expression.push_str(&format!(" - {negated}")),
                (_, None) => expression.push_str(&format!(" + {term}")),
            }
        }
        if expression.is_empty() {
            expression.push('0');
        }
        output.push_str(&format!("\n  {label:<row_width$}  {expression}"));
    }

    output
}

/// `sign * waveform(t)` as an expression in `t`, with a leading `-` when negative
fn source_term(sign: f64, waveform: &Waveform) -> String {
    let (function, amplitude, frequency) = match *waveform {
        Waveform::Dc(value) => return number(sign * value),
        Waveform::Cos {
            amplitude,
            frequency,
        } => ("cos", amplitude, frequency),
        Waveform::Sin {
            amplitude,
            frequency,
        } => ("sin", amplitude, frequency),
    };
    let wave = format!("{function}(2π·{}·t)", number(frequency));
    match sign * amplitude {
        1.0 => wave,
        -1.0 => format!("-{wave}"),
        amplitude => format!("{}·{wave}", number(amplitude)),
    }
}

/// print a diagnostic factorization of G, with `P * G = L * U`
pub(crate) fn print_lu(circuit: &Circuit, system: &MnaSystem) -> miette::Result<()> {
    print_factorization(circuit, system, &system.g, "G", "LU decomposition")
}

/// print a diagnostic factorization of the Jacobian at the operating point,
/// the matrix Newton-Raphson solved last
pub(crate) fn print_jacobian_lu(
    circuit: &Circuit,
    system: &MnaSystem,
    solution: &DcSolution,
) -> miette::Result<()> {
    match solution.jacobian() {
        Some(jacobian) => print_factorization(
            circuit,
            system,
            jacobian,
            "J",
            "LU decomposition of J = G + ∂f/∂x at the operating point",
        ),
        None => print_lu(circuit, system),
    }
}

/// a nonlinear circuit's Jacobian depends on an operating point that was not found
pub(crate) fn print_no_jacobian(reason: &str) -> miette::Result<()> {
    print_panel(
        "LU decomposition",
        &format!(
            "J = G + ∂f/∂x depends on the operating point, and {reason}; \
             no Jacobian is available to factor"
        ),
    )
}

fn print_factorization(
    circuit: &Circuit,
    system: &MnaSystem,
    matrix: &DMatrix<f64>,
    symbol: &str,
    title: &str,
) -> miette::Result<()> {
    // the solver computes its own factorization; this one is only for inspection
    let lu = matrix.clone().lu();
    let n = matrix.nrows();
    let mut p = DMatrix::<f64>::identity(n, n);
    lu.p().permute_rows(&mut p);

    let mut row_order = DVector::from_iterator(n, 0..n);
    lu.p().permute_rows(&mut row_order);
    let original_equations = equation_labels(circuit, system);
    let rows: Vec<_> = row_order
        .iter()
        .enumerate()
        .map(|(position, &original)| {
            format!(
                "[{position} <- {original}] {}",
                original_equations[original]
            )
        })
        .collect();

    let factor_positions: Vec<_> = (0..n).map(|index| format!("factor {index}")).collect();
    let original_positions: Vec<_> = (0..n).map(|index| format!("original {index}")).collect();
    let pivots: Vec<_> = (0..n).map(|index| format!("pivot {index}")).collect();
    let columns: Vec<_> = system.layout.labels().map(str::to_owned).collect();

    let body = [
        format!("P * {symbol} = L * U"),
        "factor rows: [position <- original MNA row] equation".to_owned(),
        format_matrix("P", &p, &factor_positions, &original_positions),
        format_matrix("L", &lu.l(), &rows, &pivots),
        format_matrix("U", &lu.u(), &rows, &columns),
    ]
    .join("\n\n");

    print_panel(title, &body)
}

fn equation_labels(circuit: &Circuit, system: &MnaSystem) -> Vec<String> {
    system
        .layout
        .unknowns()
        .iter()
        .map(|unknown| match unknown.kind {
            UnknownKind::NodeVoltage(id) => format!(
                "KCL {}",
                circuit
                    .node(id)
                    .expect("layout nodes belong to the circuit")
                    .name
            ),
            UnknownKind::BranchCurrent(id) => format!(
                "branch {}",
                circuit
                    .element(id)
                    .expect("layout elements belong to the circuit")
                    .name
            ),
        })
        .collect()
}

fn format_matrix(name: &str, matrix: &DMatrix<f64>, rows: &[String], columns: &[String]) -> String {
    let cells: Vec<Vec<String>> = matrix
        .row_iter()
        .map(|row| row.iter().map(|&value| number(value)).collect())
        .collect();

    format_cell_matrix(name, &cells, rows, columns)
}

fn format_cell_matrix(
    name: &str,
    cells: &[Vec<String>],
    rows: &[String],
    columns: &[String],
) -> String {
    let mut output = format!("{name}:\n");

    if cells.is_empty() || columns.is_empty() {
        output.push_str("  (empty)");
        return output;
    }

    let row_width = width(rows);

    let column_widths: Vec<_> = (0..columns.len())
        .map(|column| {
            cells
                .iter()
                .map(|row| text_width(&row[column]))
                .chain([text_width(&columns[column])])
                .max()
                .unwrap_or(0)
        })
        .collect();

    output.push_str(&format!("  {}", " ".repeat(row_width)));

    for (column, label) in columns.iter().enumerate() {
        let padding = " ".repeat(column_widths[column] - text_width(label));
        output.push_str(&format!("  {padding}{label}"));
    }

    for (label, row) in rows.iter().zip(cells) {
        output.push('\n');
        let label_padding = " ".repeat(row_width - text_width(label));
        output.push_str(&format!("  {label}{label_padding}"));

        for (column, cell) in row.iter().enumerate() {
            let padding = " ".repeat(column_widths[column] - text_width(cell));
            output.push_str(&format!("  {padding}{cell}"));
        }
    }

    output
}

/// terminal width when it cannot be detected, for example when output is piped
const DEFAULT_TERMINAL_WIDTH: usize = 80;

/// print `body` in a rounded, titled panel
///
/// panels may be taller than the terminal, which scrolls; a panel wider than
/// the terminal prints without its border so matrix columns stay intact
fn print_panel(title: &str, body: &str) -> miette::Result<()> {
    match render_panel(title, body, terminal_width()) {
        Some(panel) => println!("{panel}\n"),
        None => println!("{title}\n\n{body}\n"),
    }
    Ok(())
}

/// a rounded border with the title in the top edge and two columns of padding
/// on each side; `None` when the panel would be wider than `terminal_width`
fn render_panel(title: &str, body: &str, terminal_width: usize) -> Option<String> {
    let title = format!(" {title} ");
    let content_width = body
        .lines()
        .map(text_width)
        .chain([text_width(&title)])
        .max()
        .unwrap_or(0);
    // two columns of padding on each side of the content
    let inner_width = content_width + 4;
    if inner_width + 2 > terminal_width {
        return None;
    }

    let blank = format!("│{}│", " ".repeat(inner_width));
    let mut lines = vec![
        format!("╭{title}{}╮", "─".repeat(inner_width - text_width(&title))),
        blank.clone(),
    ];
    lines.extend(body.lines().map(|line| {
        let padding = " ".repeat(content_width - text_width(line));
        format!("│  {line}{padding}  │")
    }));
    lines.push(blank);
    lines.push(format!("╰{}╯", "─".repeat(inner_width)));

    Some(lines.join("\n"))
}

/// `COLUMNS` overrides the detected terminal width
fn terminal_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|columns| columns.parse().ok())
        .or_else(|| terminal_size::terminal_size().map(|(width, _)| usize::from(width.0)))
        .unwrap_or(DEFAULT_TERMINAL_WIDTH)
}

/// display columns occupied by `text`; `Φ`, `Δ`, and box-drawing characters
/// take several bytes but one column
fn text_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn width(labels: &[String]) -> usize {
    labels.iter().map(String::len).max().unwrap_or(0)
}

/// six significant digits, scientific notation outside `[1e-3, 1e6)`.
fn number(value: f64) -> String {
    let magnitude = value.abs();

    if magnitude < ZERO_THRESHOLD {
        return "0".to_owned();
    }

    if (1e-3..1e6).contains(&magnitude) {
        let decimals = (SIGNIFICANT_DIGITS - 1 - magnitude.log10().floor() as i32).max(0) as usize;
        return trim_fraction(format!("{value:.decimals$}"));
    }

    let formatted = format!("{value:.*e}", (SIGNIFICANT_DIGITS - 1) as usize);
    let (mantissa, exponent) = formatted.split_once('e').expect("scientific notation");

    format!("{}e{exponent}", trim_fraction(mantissa.to_owned()))
}

fn trim_fraction(mut number: String) -> String {
    if number.contains('.') {
        let trimmed = number.trim_end_matches('0').trim_end_matches('.').len();
        number.truncate(trimmed);
    }

    number
}

#[cfg(test)]
mod tests {
    use super::{number, render_panel, seconds, text_width, thousands};

    #[test]
    fn times_and_counts_are_readable() {
        for (value, expected) in [
            (0.0, "0 s"),
            (0.05, "0.05 s"),
            (1.0, "1 s"),
            (1e-3, "0.001 s"),
            (1e-4, "0.1 ms"),
            (5e-5, "50 µs"),
            (2.5e-6, "2.5 µs"),
            (5e-7, "0.5 µs"),
            (1e-10, "0.1 ns"),
        ] {
            assert_eq!(seconds(value), expected, "{value}");
        }
        for (count, expected) in [
            (0, "0"),
            (999, "999"),
            (1335, "1,335"),
            (1234567, "1,234,567"),
        ] {
            assert_eq!(thousands(count), expected);
        }
    }

    #[test]
    fn panels_draw_a_rounded_titled_border_with_padding() {
        let panel = render_panel("title", "a\nlonger line", 80).unwrap();

        assert_eq!(
            panel,
            [
                "╭ title ────────╮",
                "│               │",
                "│  a            │",
                "│  longer line  │",
                "│               │",
                "╰───────────────╯",
            ]
            .join("\n")
        );
    }

    #[test]
    fn panels_taller_than_any_terminal_keep_their_border() {
        let body: Vec<_> = (0..200).map(|line| format!("line {line}")).collect();
        let panel = render_panel("tall", &body.join("\n"), 80).unwrap();
        let lines: Vec<_> = panel.lines().collect();

        assert_eq!(lines.len(), 204);
        assert!(lines[0].starts_with("╭ tall ") && lines[0].ends_with('╮'));
        assert!(lines[203].starts_with('╰') && lines[203].ends_with('╯'));
        // "line 199" sets the width, so "line 99" gets one column of padding
        assert_eq!(lines[101], "│  line 99   │");
        let width = text_width(lines[0]);
        assert!(lines.iter().all(|line| text_width(line) == width));
    }

    #[test]
    fn wide_unicode_content_keeps_the_right_edge_aligned() {
        let panel = render_panel("Newton trace", "Φ in  ΔV\n∂f/∂x", 80).unwrap();
        let width = text_width(panel.lines().next().unwrap());

        assert!(
            panel.lines().all(|line| text_width(line) == width),
            "{panel}"
        );
    }

    #[test]
    fn panels_wider_than_the_terminal_are_not_drawn() {
        let body = "x".repeat(75);

        assert!(render_panel("wide", &body, 81).is_some());
        assert!(render_panel("wide", &body, 80).is_none());
        // a title longer than the body sets the width
        assert!(render_panel(&"t".repeat(80), "x", 80).is_none());
    }

    #[test]
    fn numbers_use_six_significant_digits_and_scientific_extremes() {
        for (value, expected) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1e-15, "0"),
            (6.0, "6"),
            (-0.039999999999999994, "-0.04"),
            (0.01, "0.01"),
            (1.0 / 3.0, "0.333333"),
            (123456.7, "123457"),
            (1e-3, "0.001"),
            (1.5e-6, "1.5e-6"),
            (-2.5e-4, "-2.5e-4"),
            (1e6, "1e6"),
            (1234567.0, "1.23457e6"),
        ] {
            assert_eq!(number(value), expected, "{value}");
        }
    }
}
