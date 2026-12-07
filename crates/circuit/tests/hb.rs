use ferrispice_circuit::{CircuitError, ElementKind, HbRequestErrorKind, compile};
use ferrispice_netlist::parse;

#[test]
fn compiles_deliverable_4_circuit() {
    let text = "* diode-RC parallel circuit (Deliverable 4)
I1 0 1 COS 10m 1kHz
D1 1 0 1e-14
R1 1 0 1k
C1 1 0 1u
.hb 1kHz 20
.end
";
    let circuit = compile(&parse(text).unwrap()).unwrap();

    assert_eq!(circuit.non_ground_nodes().count(), 1);
    assert_eq!(
        circuit.elements()[1].kind,
        ElementKind::Diode {
            saturation_current: 1e-14,
            thermal_voltage: 0.025,
        }
    );
}

#[test]
fn hb_frequency_must_be_positive_and_harmonics_nonzero() {
    for (record, expected) in [
        (
            ".hb 0 3",
            HbRequestErrorKind::NonPositiveFrequency { frequency: 0.0 },
        ),
        (
            ".hb -1k 3",
            HbRequestErrorKind::NonPositiveFrequency { frequency: -1000.0 },
        ),
        (".hb 1k 0", HbRequestErrorKind::ZeroHarmonics),
    ] {
        let text = format!("HB validation\nR1 a 0 1\n  {record}\n.end");
        let CircuitError::HarmonicBalance(error) = compile(&parse(&text).unwrap()).unwrap_err()
        else {
            panic!("{record}: expected an HB request error");
        };

        assert_eq!(&text[error.span.range()], record);
        assert_eq!(error.location.line, 3);
        assert_eq!(error.kind, expected);
    }

    for record in [".hb 1k", ".hb 1kHz 1", ".hb 60Hz 20"] {
        let text = format!("HB ok\nR1 a 0 1\n{record}\n.end");
        assert!(compile(&parse(&text).unwrap()).is_ok(), "{record}");
    }
}
