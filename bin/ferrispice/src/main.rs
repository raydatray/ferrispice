mod args;
mod csv;
mod diagnostics;
mod logger;
mod output;
mod plot;

use clap::Parser;
use ferrispice_circuit::{Circuit, Node};
use ferrispice_mna::MnaSystem;
use ferrispice_solver::{DcError, DcSolution, HbError, HbOptions, TransientError};
use miette::{IntoDiagnostic, WrapErr};

fn main() {
    let args = args::Args::parse();

    logger::init();

    if let Err(error) = run(args) {
        tracing::error!("{error}");
        eprint!("{error:?}");

        std::process::exit(1);
    }
}

fn run(args: args::Args) -> miette::Result<()> {
    let input_name = args.path.display().to_string();
    let text = std::fs::read_to_string(&args.path)
        .into_diagnostic()
        .wrap_err_with(|| format!("could not read netlist {input_name:?}"))?;

    let parsed = match ferrispice_netlist::parse(&text) {
        Ok(parsed) => parsed,
        Err(error) => return Err(diagnostics::report(error, input_name, text)),
    };

    let circuit = match ferrispice_circuit::compile(&parsed) {
        Ok(circuit) => circuit,
        Err(error) => return Err(diagnostics::report(error, input_name, text)),
    };

    // repeated `.dc` records request the same single analysis
    let requests_dc = parsed.requests_dc();
    let transient = parsed.transient_request();
    let hb = parsed.hb_request();
    let requests_analysis = requests_dc || transient.is_some() || hb.is_some();

    if args.harmonics == Some(0) {
        return Err(miette::miette!(
            help = "pass a positive integer such as `--harmonics 3` or `--harmonics 20`",
            "{input_name}: --harmonics must be at least 1, found 0",
        ));
    }

    let hb_options = args.hb_options();
    if hb.is_none() && !hb_options.is_empty() {
        return Err(miette::miette!(
            help = "add `.hb frequency [harmonics]` to the netlist to run harmonic balance",
            "{input_name}: {} require a harmonic balance analysis, but the netlist requests none",
            hb_options.join(" and "),
        ));
    }

    let waveform_outputs = args.waveform_outputs();
    if transient.is_none() && hb.is_none() && !waveform_outputs.is_empty() {
        return Err(miette::miette!(
            help = "add `.tran tstop tstep` or `.hb frequency [harmonics]` to the netlist",
            "{input_name}: {} writes time-domain waveforms, but the netlist requests neither \
             transient nor harmonic balance analysis",
            waveform_outputs.join(" and "),
        ));
    }
    if transient.is_some() && hb.is_some() && !waveform_outputs.is_empty() {
        return Err(miette::miette!(
            help = "run separate netlists when exporting waveforms with `--csv` or `--plot`",
            "{input_name}: {} is ambiguous when the netlist requests both .tran and .hb",
            waveform_outputs.join(" and "),
        ));
    }

    let plotted = if args.plot.is_some() {
        plotted_nodes(&circuit, args.plot_nodes.as_deref(), &input_name)?
    } else {
        Vec::new()
    };

    let system = if args.dump_mna || args.dump_lu {
        let system = match ferrispice_mna::assemble(&circuit) {
            Ok(system) => system,
            Err(error) => return Err(diagnostics::report(error, input_name, text)),
        };

        // matrices come before solving so they remain visible if the solve fails
        if args.dump_mna {
            output::print_mna(&circuit, &system)?;
        }

        // a nonlinear circuit's Jacobian is factored once an operating-point solve converges
        if args.dump_lu {
            if system.is_linear() {
                output::print_lu(&circuit, &system)?;
            } else if !requests_dc && transient.is_none() {
                let reason = if hb.is_some() {
                    "only harmonic balance was requested"
                } else {
                    "no analysis was requested"
                };
                output::print_no_jacobian(reason)?;
            }
        }

        Some(system)
    } else {
        None
    };

    if !requests_analysis {
        // the summary needs only the unknown layout, not the stamped matrices
        output::print_validation(&circuit, &ferrispice_mna::UnknownLayout::new(&circuit));
        return Ok(());
    }

    if requests_dc {
        let solution = match ferrispice_solver::solve_dc(&circuit) {
            Ok(solution) => solution,
            Err(error) => {
                report_failed_operating_point(&args, &circuit, system.as_ref(), &error)?;
                return Err(diagnostics::analysis(error, &circuit, input_name, text));
            }
        };

        print_operating_point(&args, &circuit, system.as_ref(), &solution)?;
        output::print_solution(&circuit, &solution)?;
    }

    if let Some((stop, step)) = transient {
        let solution = match ferrispice_solver::solve_transient(&circuit, stop, step) {
            Ok(solution) => solution,
            Err(error) => {
                // with `.dc` the operating point was already solved and reported
                if let (false, TransientError::OperatingPoint(error)) = (requests_dc, &error) {
                    report_failed_operating_point(&args, &circuit, system.as_ref(), error)?;
                }
                return Err(diagnostics::transient(error, &circuit, input_name, text));
            }
        };

        // the operating-point flags describe the initial state when no `.dc`
        // printed it already
        if !requests_dc {
            print_operating_point(&args, &circuit, system.as_ref(), solution.operating_point())?;
        }

        let mut written = Vec::new();
        if let Some(path) = &args.csv {
            let columns: Vec<_> = solution.columns().collect();
            csv::write_csv(path, solution.times(), &columns)
                .into_diagnostic()
                .wrap_err_with(|| format!("could not write CSV {:?}", path.display()))?;
            written.push(path.as_path());
        }
        if let Some(path) = &args.plot {
            let times = solution.times();
            let series = build_plot_series(times, &plotted, |id| {
                solution
                    .node_voltage(id)
                    .expect("plotted nodes belong to the solved circuit")
            });
            let x_max = times.last().copied().unwrap_or(0.0);
            plot::write_svg(path, circuit.title(), x_max, &series)
                .map_err(|error| miette::miette!("{error}"))
                .wrap_err_with(|| format!("could not write plot {:?}", path.display()))?;
            written.push(path.as_path());
        }

        output::print_transient(&circuit, &solution, stop, step, &written)?;
    }

    if let Some((frequency, netlist_harmonics)) = hb {
        let harmonics = args.harmonics.unwrap_or(netlist_harmonics);
        let hb_system = match ferrispice_solver::assemble_hb(&circuit, frequency, harmonics) {
            Ok(hb_system) => hb_system,
            Err(error) => return Err(diagnostics::hb(error, &circuit, input_name, text)),
        };

        // dump Ḡ, C̄, Ω̄, B̄ before solving so they stay visible if solving fails
        if args.dump_hb {
            output::print_hb_system(&hb_system)?;
        }

        let solution =
            match ferrispice_solver::solve_hb_system(&circuit, &hb_system, &HbOptions::default()) {
                Ok(solution) => solution,
                Err(error) => {
                    if args.trace_newton
                        && !requests_dc
                        && transient.is_none()
                        && let HbError::SourceStepping(failure) = &error
                    {
                        output::print_failed_hb_trace(&hb_system, failure)?;
                    }
                    return Err(diagnostics::hb(error, &circuit, input_name, text));
                }
            };

        if args.trace_newton && !requests_dc && transient.is_none() {
            output::print_hb_trace(&solution)?;
        }
        if args.dump_hb {
            output::print_hb_solution_dump(&hb_system, &solution)?;
        }

        let mut written = Vec::new();
        if let Some(path) = &args.csv {
            let columns: Vec<_> = solution.columns().collect();
            csv::write_csv(path, solution.times(), &columns)
                .into_diagnostic()
                .wrap_err_with(|| format!("could not write CSV {:?}", path.display()))?;
            written.push(path.as_path());
        }
        if let Some(path) = &args.plot {
            let times = solution.times();
            let series = build_plot_series(times, &plotted, |id| {
                solution
                    .node_voltage(id)
                    .expect("plotted nodes belong to the solved circuit")
            });
            plot::write_svg(path, circuit.title(), solution.period(), &series)
                .map_err(|error| miette::miette!("{error}"))
                .wrap_err_with(|| format!("could not write plot {:?}", path.display()))?;
            written.push(path.as_path());
        }

        output::print_hb(&circuit, &solution, &written)?;
    }

    Ok(())
}

fn build_plot_series<'a>(
    times: &[f64],
    nodes: &[&'a Node],
    mut voltages: impl FnMut(ferrispice_circuit::NodeId) -> Vec<f64>,
) -> Vec<(&'a str, Vec<(f64, f64)>)> {
    nodes
        .iter()
        .map(|node| {
            let points = times.iter().copied().zip(voltages(node.id)).collect();
            (node.name.as_str(), points)
        })
        .collect()
}

/// the nodes named by `--plot-nodes`, or every non-ground node
fn plotted_nodes<'a>(
    circuit: &'a Circuit,
    names: Option<&[String]>,
    input_name: &str,
) -> miette::Result<Vec<&'a Node>> {
    let Some(names) = names else {
        return Ok(circuit.non_ground_nodes().collect());
    };

    let unknown: Vec<_> = names
        .iter()
        .filter(|name| circuit.find_node(name).is_none())
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        let available: Vec<_> = circuit
            .non_ground_nodes()
            .map(|node| node.name.as_str())
            .collect();
        return Err(miette::miette!(
            help = format!("the circuit's nodes are: {}", available.join(", ")),
            "{input_name}: --plot-nodes names {} not in the circuit: {}",
            if unknown.len() == 1 {
                "a node"
            } else {
                "nodes"
            },
            unknown.join(", "),
        ));
    }

    Ok(names
        .iter()
        .filter_map(|name| circuit.find_node(name))
        .map(|id| circuit.node(id).expect("found nodes belong to the circuit"))
        .collect())
}

/// the Newton trace, `f(x*)`, and the Jacobian's factors at an operating point
fn print_operating_point(
    args: &args::Args,
    circuit: &Circuit,
    system: Option<&MnaSystem>,
    solution: &DcSolution,
) -> miette::Result<()> {
    if args.trace_newton {
        output::print_trace(circuit, solution)?;
    }

    if let Some(system) = system {
        if args.dump_mna {
            output::print_f_at_solution(circuit, system, solution)?;
        }
        if args.dump_lu && !system.is_linear() {
            output::print_jacobian_lu(circuit, system, solution)?;
        }
    }

    Ok(())
}

/// what remains inspectable after the operating point could not be found
fn report_failed_operating_point(
    args: &args::Args,
    circuit: &Circuit,
    system: Option<&MnaSystem>,
    error: &DcError,
) -> miette::Result<()> {
    // the iterations leading up to a failure stay inspectable
    if let (true, DcError::SourceStepping(failure)) = (args.trace_newton, error) {
        output::print_failed_trace(circuit, failure)?;
    }
    if args.dump_lu && system.is_some_and(|system| !system.is_linear()) {
        output::print_no_jacobian("the nonlinear solve did not converge")?;
    }

    Ok(())
}
