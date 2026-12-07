mod dc;
mod hb;
mod linear;
mod newton;
mod stepping;
mod transient;

pub use dc::{DcError, DcMethod, DcSolution, SOURCE_STEPPING, SourceSteppingFailure, solve_dc};
pub use hb::{
    HarmonicComponent, HbError, HbMethod, HbOptions, HbSolution, HbSystem, UnknownSpectrum,
    assemble_hb, solve_hb, solve_hb_system, solve_hb_with,
};
pub use linear::{ABSOLUTE_TOLERANCE, RELATIVE_TOLERANCE, SolveError, solve_linear};
pub use newton::{
    NewtonError, NewtonErrorKind, NewtonIteration, NewtonOptions, NewtonProblem, NewtonSolution,
    solve_newton,
};
pub use stepping::{StepAttempt, StepOptions, SteppingError, SteppingOutcome, advance};
pub use transient::{
    TransientError, TransientOptions, TransientSolution, TransientStats, TransientStepFailure,
    solve_transient, solve_transient_with,
};
