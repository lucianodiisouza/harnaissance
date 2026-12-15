/// Parses a duration such as "1h30m", "45s" or "2d" into seconds.
/// Units are d (86400), h (3600), m (60) and s (1); parts may repeat or
/// appear in any order. Returns None for an empty string, a number without a
/// unit, a unit without a number or any other character.
pub fn parse_duration(_input: &str) -> Option<u64> {
    todo!("parse_duration")
}
