use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    about = "parse, validate, and simulate a circuit netlist",
    long_about = "parse, validate, and simulate a circuit netlist.\n\n\
        A .dc record in the netlist requests DC analysis and prints the MNA \
        unknown vector: non-ground node voltages and explicit branch currents. \
        Linear circuits are solved directly; circuits with diodes are solved by \
        Newton-Raphson, ramping the sources up from zero if needed.\n\n\
        A .tran tstop tstep record requests a transient analysis by backward \
        Euler from the DC operating point, and prints a summary; --csv and \
        --plot write the waveforms. Note the argument order: the stop time \
        comes first, the reverse of standard SPICE's .tran tstep tstop.\n\n\
        A .hb frequency [harmonics] record requests a harmonic balance analysis \
        in the real Fourier basis (default 3 harmonics); --harmonics overrides \
        the harmonic count, --dump-hb prints Ḡ, C̄, Ω̄, B̄, X̄, and F̄(X̄*), and \
        --csv / --plot export the periodic waveform.\n\n\
        Positive current flows from an element's first terminal to its second."
)]
pub(crate) struct Args {
    /// path to the circuit netlist
    #[arg(value_name = "netlist")]
    pub path: PathBuf,

    /// print the MNA matrices G, C, b, the nonlinear vector f(x), and unknown
    /// ordering; time-varying sources also print b(t)
    #[arg(long)]
    pub dump_mna: bool,

    /// print the harmonic balance system Ḡ, C̄, Ω̄, B̄, and the solved vectors
    /// X̄ and F̄(X̄*); needs .hb in the netlist
    #[arg(long)]
    pub dump_hb: bool,

    /// override the harmonic count H of a .hb analysis (must be at least 1);
    /// needs .hb in the netlist
    #[arg(long, value_name = "count")]
    pub harmonics: Option<usize>,

    /// print the LU factors L, U and row-permutation matrix P for G, or for the
    /// Jacobian J at the operating point of a nonlinear circuit
    #[arg(long)]
    pub dump_lu: bool,

    /// print every Newton-Raphson iteration and source-stepping attempt
    #[arg(long)]
    pub trace_newton: bool,

    /// write every unknown at every time point to a CSV file;
    /// needs .tran or .hb in the netlist
    #[arg(long, value_name = "path")]
    pub csv: Option<PathBuf>,

    /// plot node voltages against time to an SVG file; needs .tran or .hb in
    /// the netlist
    #[arg(long, value_name = "path")]
    pub plot: Option<PathBuf>,

    /// plot only these comma-separated nodes instead of every non-ground node
    #[arg(long, value_name = "nodes", value_delimiter = ',', requires = "plot")]
    pub plot_nodes: Option<Vec<String>>,
}

impl Args {
    /// the options that write time-domain waveforms (`.tran` or `.hb`)
    pub(crate) fn waveform_outputs(&self) -> Vec<&'static str> {
        let mut flags = Vec::new();
        if self.csv.is_some() {
            flags.push("--csv");
        }
        if self.plot.is_some() {
            flags.push("--plot");
        }
        flags
    }

    /// the options that only a `.hb` analysis can satisfy
    pub(crate) fn hb_options(&self) -> Vec<&'static str> {
        let mut flags = Vec::new();
        if self.dump_hb {
            flags.push("--dump-hb");
        }
        if self.harmonics.is_some() {
            flags.push("--harmonics");
        }
        flags
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(arguments: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("ferrispice").chain(arguments.iter().copied()))
    }

    #[test]
    fn flag_may_precede_or_follow_the_path() {
        for arguments in [["a.cir", "--dump-mna"], ["--dump-mna", "a.cir"]] {
            let args = parse_strs(&arguments).unwrap();
            assert_eq!(args.path, PathBuf::from("a.cir"));
            assert!(args.dump_mna);
        }
        assert!(!parse_strs(&["a.cir"]).unwrap().dump_mna);
    }

    #[test]
    fn lu_flag_is_independent_and_can_be_combined_with_mna() {
        for arguments in [["a.cir", "--dump-lu"], ["--dump-lu", "a.cir"]] {
            let args = parse_strs(&arguments).unwrap();
            assert!(args.dump_lu);
            assert!(!args.dump_mna);
        }
        let args = parse_strs(&["--dump-mna", "a.cir", "--dump-lu"]).unwrap();
        assert!(args.dump_mna && args.dump_lu);
        assert!(!parse_strs(&["a.cir"]).unwrap().dump_lu);
    }

    #[test]
    fn trace_flag_is_independent_of_the_dump_flags() {
        let args = parse_strs(&["a.cir", "--trace-newton"]).unwrap();
        assert!(args.trace_newton && !args.dump_mna && !args.dump_lu);
        let args = parse_strs(&["--trace-newton", "--dump-lu", "a.cir", "--dump-mna"]).unwrap();
        assert!(args.trace_newton && args.dump_mna && args.dump_lu);
        assert!(!parse_strs(&["a.cir"]).unwrap().trace_newton);
    }

    #[test]
    fn csv_takes_a_path() {
        let args = parse_strs(&["a.cir", "--csv", "out/hwr.csv"]).unwrap();
        assert_eq!(args.csv, Some(PathBuf::from("out/hwr.csv")));
        assert_eq!(args.waveform_outputs(), ["--csv"]);
        assert!(parse_strs(&["a.cir", "--csv"]).is_err());
        assert!(
            parse_strs(&["a.cir"])
                .unwrap()
                .waveform_outputs()
                .is_empty()
        );
    }

    #[test]
    fn plot_nodes_are_comma_separated_and_need_a_plot() {
        let args = parse_strs(&["a.cir", "--plot", "hwr.svg", "--plot-nodes", "n1,n2"]).unwrap();
        assert_eq!(args.plot, Some(PathBuf::from("hwr.svg")));
        assert_eq!(
            args.plot_nodes,
            Some(vec!["n1".to_owned(), "n2".to_owned()])
        );
        assert_eq!(args.waveform_outputs(), ["--plot"]);

        let args = parse_strs(&["a.cir", "--csv", "a.csv", "--plot", "a.svg"]).unwrap();
        assert_eq!(args.waveform_outputs(), ["--csv", "--plot"]);
        assert!(args.plot_nodes.is_none());

        assert!(parse_strs(&["a.cir", "--plot-nodes", "n1"]).is_err());
    }

    #[test]
    fn hb_flags_parse_independently() {
        let args = parse_strs(&["a.cir", "--dump-hb", "--harmonics", "20"]).unwrap();
        assert!(args.dump_hb);
        assert_eq!(args.harmonics, Some(20));
        assert_eq!(args.hb_options(), ["--dump-hb", "--harmonics"]);

        assert!(parse_strs(&["a.cir", "--harmonics"]).is_err());
        assert!(parse_strs(&["a.cir", "--harmonics", "-1"]).is_err());
    }

    #[test]
    fn rejects_unknown_options_and_extra_paths() {
        assert!(parse_strs(&["a.cir", "--verbose"]).is_err());
        assert!(parse_strs(&["a.cir", "b.cir"]).is_err());
        assert!(parse_strs(&["--dump-mna"]).is_err());
        assert!(parse_strs(&["--dump-lu"]).is_err());
        assert_eq!(
            parse_strs(&["a.cir", "--help"]).unwrap_err().kind(),
            clap::error::ErrorKind::DisplayHelp
        );
    }
}
