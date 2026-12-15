use rust_parse_duration::parse_duration;

#[test]
fn single_units() {
    assert_eq!(parse_duration("45s"), Some(45));
    assert_eq!(parse_duration("2m"), Some(120));
    assert_eq!(parse_duration("3h"), Some(10800));
    assert_eq!(parse_duration("2d"), Some(172800));
}

#[test]
fn combined_units() {
    assert_eq!(parse_duration("1h30m"), Some(5400));
    assert_eq!(parse_duration("1d1h1m1s"), Some(90061));
}

#[test]
fn bad_input_is_none() {
    for bad in ["", "10", "h", "5x", "1h 30m", "-3s"] {
        assert_eq!(parse_duration(bad), None, "{bad:?}");
    }
}
