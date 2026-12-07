use ferrispice_netlist::{
    Analysis, DEFAULT_HB_HARMONICS, NetlistPosition, ParseErrorKind, ParsedKind, ParsedWaveform,
    parse,
};

const DELIVERABLE_4: &str = "* diode-RC parallel circuit (Deliverable 4)
I1 0 1 COS 10m 1kHz
D1 1 0 1e-14
R1 1 0 1k
C1 1 0 1u
.hb 1kHz 20
.end
";

#[test]
fn parses_deliverable_4_netlist() {
    let parsed = parse(DELIVERABLE_4).unwrap();

    assert_eq!(parsed.title, "* diode-RC parallel circuit (Deliverable 4)");
    assert_eq!(parsed.elements.len(), 4);
    assert_eq!(parsed.elements[0].positive, "0");
    assert_eq!(parsed.elements[0].negative, "1");
    assert_eq!(
        parsed.elements[0].kind,
        ParsedKind::CurrentSource {
            waveform: ParsedWaveform::Cos {
                amplitude: 10e-3,
                frequency: 1000.0,
            }
        }
    );
    assert_eq!(
        parsed.elements[1].kind,
        ParsedKind::Diode {
            saturation_current: Some(1e-14),
            thermal_voltage: None,
        }
    );
    assert_eq!(parsed.hb_request(), Some((1000.0, 20)));
    assert_eq!(
        parsed.analyses[0].kind,
        Analysis::Hb {
            frequency: 1000.0,
            harmonics: 20,
        }
    );
    assert_eq!(
        &DELIVERABLE_4[parsed.analyses[0].span.range()],
        ".hb 1kHz 20"
    );
    assert!(!parsed.requests_dc());
    assert_eq!(parsed.transient_request(), None);
}

#[test]
fn hb_defaults_harmonics_when_omitted_and_is_case_insensitive() {
    let parsed = parse("Title\n.HB 1000\n.end").unwrap();

    assert_eq!(parsed.hb_request(), Some((1000.0, DEFAULT_HB_HARMONICS)));
    assert_eq!(DEFAULT_HB_HARMONICS, 3);
}

#[test]
fn dc_tran_and_hb_may_coexist_in_any_order() {
    let parsed = parse("Title\n.hb 60Hz 10\nR1 a 0 1\n.tran 10m 100u\n.dc\n.end").unwrap();

    assert!(parsed.requests_dc());
    assert_eq!(parsed.transient_request(), Some((0.01, 1e-4)));
    assert_eq!(parsed.hb_request(), Some((60.0, 10)));
}

#[test]
fn a_second_hb_points_at_itself_and_names_the_first() {
    let text = "Title\n.hb 1k 5\nR1 a 0 1\n  .hb 1k 10\n.end";
    let error = parse(text).unwrap_err();

    assert_eq!(error.location, NetlistPosition::new(4, 3));
    assert_eq!(&text[error.span.range()], ".hb 1k 10");
    assert_eq!(
        error.kind,
        ParseErrorKind::DuplicateHarmonicBalance {
            first: NetlistPosition::new(2, 1),
        }
    );
}

#[test]
fn hb_rejects_wrong_field_counts_and_invalid_values() {
    for record in [".hb", ".hb 1k 2 3"] {
        let text = format!("Title\n{record}\n.end");
        let error = parse(&text).unwrap_err();

        assert_eq!(&text[error.span.range()], record);
        assert_eq!(
            error.kind,
            ParseErrorKind::WrongFieldCount {
                expected: ".hb frequency [harmonics]",
                found: record.split_whitespace().count(),
            }
        );
    }

    for (text, bad) in [
        ("Title\n.hb fast 5\n.end", "fast"),
        ("Title\n.hb NaN 5\n.end", "NaN"),
    ] {
        let error = parse(text).unwrap_err();
        assert_eq!(&text[error.span.range()], bad);
    }

    for bad in ["0.5", "-2", "+3", "1k", "abc"] {
        let text = format!("Title\n.hb 1k {bad}\n.end");
        let error = parse(&text).unwrap_err();

        assert_eq!(&text[error.span.range()], bad);
        assert_eq!(
            error.kind,
            ParseErrorKind::InvalidHarmonicCount {
                value: bad.to_owned(),
            }
        );
    }
}
