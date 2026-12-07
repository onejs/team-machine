use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer};

#[derive(Debug, Clone)]
pub struct Cron {
    pub pattern: String,
    fields: [u64; 5],
    any_day: bool,
    any_weekday: bool,
}

impl Cron {
    fn parse(pattern: &str) -> Result<Self> {
        let parts: Vec<_> = pattern.split_whitespace().collect();
        ensure!(parts.len() == 5, "cron needs five fields");
        let bounds = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
        let mut fields = [0; 5];
        for (index, part) in parts.iter().enumerate() {
            let (min, max) = bounds[index];
            for item in part.split(',') {
                let has_step = item.contains('/');
                let (range, step) = match item.split_once('/') {
                    Some((range, step)) => {
                        (range, step.parse::<u32>().context("invalid cron step")?)
                    }
                    None => (item, 1),
                };
                ensure!(step > 0, "cron step must be positive");
                let number = |value: &str| -> Result<u32> {
                    let upper = value.to_ascii_uppercase();
                    let named = if index == 3 {
                        [
                            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT",
                            "NOV", "DEC",
                        ]
                        .iter()
                        .position(|v| *v == upper)
                        .map(|n| n as u32 + 1)
                    } else if index == 4 {
                        ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]
                            .iter()
                            .position(|v| *v == upper)
                            .map(|n| n as u32)
                    } else {
                        None
                    };
                    let number = match named {
                        Some(value) => value,
                        None => value.parse::<u32>().context("invalid cron value")?,
                    };
                    ensure!((min..=max).contains(&number), "cron value out of range");
                    Ok(number)
                };
                let (start, end) = if range == "*" {
                    (min, max)
                } else if let Some((start, end)) = range.split_once('-') {
                    (number(start)?, number(end)?)
                } else {
                    let n = number(range)?;
                    (n, if has_step { max } else { n })
                };
                ensure!(start <= end, "invalid cron range");
                for value in (start..=end).step_by(step as usize) {
                    fields[index] |= 1u64 << if index == 4 && value == 7 { 0 } else { value };
                }
            }
        }
        Ok(Self {
            pattern: pattern.to_string(),
            fields,
            any_day: parts[2] == "*",
            any_weekday: parts[4] == "*",
        })
    }

    pub fn has_possible_date(&self) -> bool {
        if !self.any_weekday || self.any_day {
            return true;
        }
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
            .into_iter()
            .enumerate()
            .any(|(index, days)| {
                self.fields[3] & (1u64 << (index + 1)) != 0
                    && (1..=days).any(|day| self.fields[2] & (1u64 << day) != 0)
            })
    }

    pub fn matches_hour(&self, hour: u32, day: u32, month: u32, weekday: u32) -> bool {
        let contains = |index, value| self.fields[index] & (1u64 << value) != 0;
        let day_matches = contains(2, day);
        let weekday_matches = contains(4, weekday);
        let date_matches = if self.any_day {
            weekday_matches
        } else if self.any_weekday {
            day_matches
        } else {
            day_matches || weekday_matches
        };
        contains(1, hour) && contains(3, month) && date_matches
    }

    pub fn matches(&self, minute: u32, hour: u32, day: u32, month: u32, weekday: u32) -> bool {
        self.fields[0] & (1u64 << minute) != 0 && self.matches_hour(hour, day, month, weekday)
    }
}

impl<'de> Deserialize<'de> for Cron {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let pattern = String::deserialize(deserializer)?;
        Self::parse(&pattern).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_field_cron_ranges_steps_names_and_day_or_semantics() {
        let cron = Cron::parse("*/15 9-17 1 JAN,MAR MON-FRI").unwrap();
        assert!(cron.matches(15, 9, 2, 1, 1));
        assert!(cron.matches(30, 17, 1, 3, 0));
        assert!(!cron.matches(16, 9, 2, 1, 1));
        assert!(!cron.matches(15, 18, 2, 1, 1));
        assert!(!cron.matches(15, 9, 2, 2, 1));
        assert!(!cron.matches(15, 9, 2, 1, 0));
        assert!(Cron::parse("0 0 * * 7").unwrap().matches(0, 0, 1, 1, 0));
        assert!(!Cron::parse("0 0 31 FEB *").unwrap().has_possible_date());
        assert!(Cron::parse("0 0 29 FEB *").unwrap().has_possible_date());
        for invalid in [
            "* * * *",
            "*/0 * * * *",
            "0 24 * * *",
            "0 0 0 * *",
            "0 0 * * 8",
            "0 0 * JAN-FOO *",
        ] {
            assert!(Cron::parse(invalid).is_err(), "{invalid}");
        }
    }
}
