//! An Android Automotive device's rotary controller (#4785): turns through `cmd car_service
//! inject-rotary`, nudges as the car's system navigation keys (`inject-key 280`-`283`) and the
//! center press as `input keyevent 23`.

/// The most ticks one call turns (AutoMobile's limit).
pub const MAX_TICKS: u32 = 50;

/// The time between two ticks of one turn.
const TICK_MS: u32 = 20;

/// The controller's presses, by `rotary`'s `press`.
pub const PRESSES: [(&str, &str); 5] = [
    ("up", "cmd car_service inject-key 280"),
    ("down", "cmd car_service inject-key 281"),
    ("left", "cmd car_service inject-key 282"),
    ("right", "cmd car_service inject-key 283"),
    ("select", "input keyevent 23"),
];

/// The shell line of a press.
pub fn press(name: &str) -> Result<&'static str, String> {
    PRESSES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, line)| *line)
        .ok_or_else(|| format!("`press` must be up, down, left, right or select, not `{name}`"))
}

/// The shell line that turns it by `ticks` (positive is clockwise): one event per tick, their
/// times given as `inject-rotary` takes them, each one's age in ms, oldest first.
pub fn turn(ticks: i32) -> Result<String, String> {
    let n = ticks.unsigned_abs();
    if n == 0 || n > MAX_TICKS {
        return Err(format!("a car's rotary controller turns 1 to {MAX_TICKS} `ticks` a call (negative: counterclockwise), not {ticks}"));
    }
    let ages: Vec<String> = (0..n).rev().map(|i| (i * TICK_MS).to_string()).collect();
    Ok(format!("cmd car_service inject-rotary -c {} -dt {}", ticks > 0, ages.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_and_presses_are_car_service_commands() {
        assert_eq!(turn(3).as_deref(), Ok("cmd car_service inject-rotary -c true -dt 40 20 0"));
        assert_eq!(turn(-1).as_deref(), Ok("cmd car_service inject-rotary -c false -dt 0"));
        assert!(turn(0).is_err() && turn(51).is_err() && turn(i32::MIN).is_err());
        assert_eq!(press("left"), Ok("cmd car_service inject-key 282"));
        assert_eq!(press("select"), Ok("input keyevent 23"));
        assert!(press("back").expect_err("unknown").contains("up, down, left, right or select"));
    }
}
