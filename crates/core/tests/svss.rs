use codoseo_core::svss::{Band, Evidence, Intent, Level, ParseError, Reach, Vector};

#[test]
fn parses_with_or_without_the_prefix_and_prints_canonically() {
    let v = Vector::parse("SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U").unwrap();
    assert_eq!(v, Vector::parse("IX:B/AI:B/CR:H/UX:H/EV:D/IN:U").unwrap());
    assert_eq!(v.ix, Reach::Blocks);
    assert_eq!(v.rk, Level::None);
    assert_eq!(v.ev, Evidence::Documented);
    assert_eq!(v.intent, Intent::Mistake);
    assert_eq!(v.to_string(), "SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U");
    // An explicit N is accepted and left out when printed.
    let n = Vector::parse("IX:B/RK:N/EV:D/IN:U").unwrap();
    assert_eq!(n.to_string(), "SVSS:1.0/IX:B/EV:D/IN:U");
}

#[test]
fn rejects_what_the_spec_rules_out() {
    let err = |s| Vector::parse(s).unwrap_err();
    assert_eq!(err("IX:B"), ParseError::Missing);
    assert_eq!(err("IX:B/EV:D"), ParseError::Missing);
    assert_eq!(err("ZZ:B/EV:D/IN:U"), ParseError::UnknownMetric);
    assert_eq!(err("IX:H/EV:D/IN:U"), ParseError::BadValue);
    assert_eq!(err("RK:B/EV:D/IN:U"), ParseError::BadValue);
    assert_eq!(err("AI:B/IX:B/EV:D/IN:U"), ParseError::OutOfOrder);
    assert_eq!(err("IX:B/IX:D/EV:D/IN:U"), ParseError::OutOfOrder);
    assert_eq!(err("IX:B/EV:D/IN:U/"), ParseError::Malformed);
    assert_eq!(err("IX-B/EV:D/IN:U"), ParseError::Malformed);
    assert_eq!(err("IX:BB/EV:D/IN:U"), ParseError::Malformed);
    assert_eq!(err(""), ParseError::Missing);
}

#[test]
fn scores_follow_the_formula_and_round_up() {
    let s = |v| Vector::of(v).score().to_string();
    // 1 - 0.2 x 0.3 x 0.65 x 0.65 = 0.97465, rounded up.
    assert_eq!(s("IX:B/AI:B/CR:H/UX:H/EV:D/IN:U"), "9.8");
    assert_eq!(s("IX:B/EV:D/IN:U"), "8.0");
    assert_eq!(s("AI:B/EV:D/IN:U"), "7.0");
    // 0.15 x 1.0 x 1.0 is 1.5 with float noise; it must not round up to 1.6.
    assert_eq!(s("RK:L/EV:D/IN:U"), "1.5");
    // No harm at all is 0, the None band.
    assert_eq!(s("EV:P/IN:U"), "0.0");
    // Everything at its worst stays under 10.
    assert_eq!(s("IX:B/AI:B/RK:H/CR:H/UX:H/EV:D/IN:U"), "9.9");
}

#[test]
fn bands_follow_cvss() {
    let band = |v| Vector::of(v).score().band();
    assert_eq!(band("EV:P/IN:U"), Band::None);
    assert_eq!(band("UX:L/EV:P/IN:U"), Band::Low);
    assert_eq!(band("IX:D/RK:L/EV:D/IN:U"), Band::Medium);
    assert_eq!(band("IX:B/EV:D/IN:U"), Band::High);
    assert_eq!(band("IX:B/AI:B/CR:H/UX:H/EV:D/IN:U"), Band::Critical);
    assert!(Band::Critical < Band::High && Band::Low < Band::None);
}
