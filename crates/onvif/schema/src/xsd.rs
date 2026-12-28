//! XSD scalar types (`xs:duration` and `xs:dateTime`) used in ONVIF payloads.

use chrono::{DateTime as ChronoDateTime, FixedOffset, format::ParseError};
use std::{fmt, fmt::Write as _, str::FromStr};

/// Represents an ISO-8601 / XSD `xs:duration` value.
#[derive(Default, Clone, PartialEq, PartialOrd, Debug)]
pub struct Duration {
    pub is_negative: bool,
    pub years: u64,
    pub months: u64,
    pub days: u64,
    pub hours: u64,
    pub minutes: u64,
    pub seconds: f64,
}

impl Duration {
    /// Converts a fixed-unit duration (days/hours/minutes/seconds) into [`std::time::Duration`].
    ///
    /// # Errors
    /// Rejects negative, non-finite, overflowing, or calendar-relative (year/month) durations.
    pub fn to_std_duration(&self) -> Result<std::time::Duration, String> {
        if self.is_negative {
            return Err("Negative duration cannot be converted to std::time::Duration".into());
        }
        if self.years > 0 || self.months > 0 {
            return Err(
                "Duration with months or years require a starting date to be converted".into(),
            );
        }
        if !self.seconds.is_finite() || self.seconds < 0.0 {
            return Err("Duration seconds must be finite and non-negative".into());
        }
        let secs_part = std::time::Duration::try_from_secs_f64(self.seconds)
            .map_err(|_| "Duration seconds out of range".to_owned())?;
        let dhms = self
            .days
            .checked_mul(24)
            .and_then(|h| h.checked_add(self.hours))
            .and_then(|h| h.checked_mul(60))
            .and_then(|m| m.checked_add(self.minutes))
            .and_then(|m| m.checked_mul(60))
            .ok_or_else(|| "Duration overflowed u64 seconds".to_owned())?;
        std::time::Duration::from_secs(dhms)
            .checked_add(secs_part)
            .ok_or_else(|| "Duration overflowed std::time::Duration".to_owned())
    }
}

struct DurationParseState {
    is_p_found: bool,
    is_t_found: bool,
    last_component: i32,
    number: u64,
    is_number_empty: bool,
    is_dot_found: bool,
    numer: u64,
    denom: u64,
}

impl DurationParseState {
    const fn new() -> Self {
        Self {
            is_p_found: false,
            is_t_found: false,
            last_component: 0,
            number: 0,
            is_number_empty: true,
            is_dot_found: false,
            numer: 0,
            denom: 1,
        }
    }

    fn take_int(&mut self, slot: &mut u64, idx: i32, name: &str, sym: char) -> Result<(), String> {
        if self.is_number_empty {
            return Err(format!(
                "No value is specified for {name}, so '{sym}' must not be present"
            ));
        }
        if self.is_dot_found {
            return Err("Only the seconds can be expressed as a decimal".into());
        }
        if self.last_component >= idx {
            return Err("Bad order of duration components".into());
        }
        *slot = self.number;
        self.last_component = idx;
        self.number = 0;
        self.is_number_empty = true;
        Ok(())
    }

    fn take_seconds(&mut self, seconds: &mut f64) -> Result<(), String> {
        if self.is_number_empty {
            return Err("No value is specified for seconds, so 'S' must not be present".into());
        }
        if self.is_dot_found && self.denom == 1 {
            return Err("At least one digit must follow the decimal point if it appears".into());
        }
        if self.last_component >= 6 {
            return Err("Bad order of duration components".into());
        }
        *seconds = self.number as f64 + self.numer as f64 / self.denom as f64;
        self.last_component = 6;
        self.number = 0;
        self.is_number_empty = true;
        Ok(())
    }

    fn push_digit(&mut self, digit: char) -> Result<(), String> {
        let Some(val) = digit.to_digit(10) else {
            return Err("Incorrect character occurred".into());
        };
        let val = u64::from(val);
        if self.is_dot_found {
            self.numer = self
                .numer
                .checked_mul(10)
                .and_then(|n| n.checked_add(val))
                .ok_or_else(|| "Duration fraction overflow".to_owned())?;
            self.denom = self
                .denom
                .checked_mul(10)
                .ok_or_else(|| "Duration fraction denominator overflow".to_owned())?;
        } else {
            self.number = self
                .number
                .checked_mul(10)
                .and_then(|n| n.checked_add(val))
                .ok_or_else(|| "Duration component overflow".to_owned())?;
            self.is_number_empty = false;
        }
        Ok(())
    }
}

impl FromStr for Duration {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut dur = Self::default();
        if s.is_empty() {
            return Ok(dur);
        }
        let mut st = DurationParseState::new();
        for (i, c) in s.chars().enumerate() {
            match c {
                '-' if i == 0 => dur.is_negative = true,
                '-' => return Err("The minus sign must appear first".into()),
                'P' if i == 0 || (i == 1 && dur.is_negative) => st.is_p_found = true,
                'P' => return Err("Symbol 'P' occurred at the wrong position".into()),
                'T' => {
                    if st.is_t_found || !st.is_number_empty {
                        return Err("Invalid 'T' designator in duration".into());
                    }
                    st.is_t_found = true;
                    st.last_component = 3;
                }
                'Y' => st.take_int(&mut dur.years, 1, "years", 'Y')?,
                'M' if st.is_t_found => st.take_int(&mut dur.minutes, 5, "minutes", 'M')?,
                'M' => st.take_int(&mut dur.months, 2, "months", 'M')?,
                'D' => st.take_int(&mut dur.days, 3, "days", 'D')?,
                'H' if st.is_t_found => st.take_int(&mut dur.hours, 4, "hours", 'H')?,
                'H' => return Err("No symbol 'T' found before hours components".into()),
                'S' if st.is_t_found => st.take_seconds(&mut dur.seconds)?,
                'S' => return Err("No symbol 'T' found before seconds components".into()),
                '.' => {
                    if st.is_dot_found || st.is_number_empty {
                        return Err("Invalid decimal point in duration".into());
                    }
                    st.is_dot_found = true;
                }
                digit => st.push_digit(digit)?,
            }
        }
        if !st.is_number_empty
            || !st.is_p_found
            || st.last_component == 0
            || (st.last_component <= 3 && st.is_t_found)
        {
            return Err("Incomplete or malformed XSD duration".into());
        }
        Ok(dur)
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = if self.is_negative {
            "-P".to_owned()
        } else {
            "P".to_owned()
        };
        let mut date_str = String::new();
        if self.years > 0 {
            write!(&mut date_str, "{}Y", self.years)?;
        }
        if self.months > 0 {
            write!(&mut date_str, "{}M", self.months)?;
        }
        if self.days > 0 {
            write!(&mut date_str, "{}D", self.days)?;
        }
        let mut time_str = String::new();
        if self.hours > 0 {
            write!(&mut time_str, "{}H", self.hours)?;
        }
        if self.minutes > 0 {
            write!(&mut time_str, "{}M", self.minutes)?;
        }
        if self.seconds > 0.0 {
            write!(&mut time_str, "{}S", self.seconds)?;
        }
        if time_str.is_empty() {
            if date_str.is_empty() {
                s.push_str("PT0S");
                return f.write_str("PT0S");
            }
            s.push_str(&date_str);
        } else {
            s.push_str(&date_str);
            s.push('T');
            s.push_str(&time_str);
        }
        f.write_str(&s)
    }
}

/// Represents an ISO-8601 / XSD `xs:dateTime` timestamp.
#[derive(PartialEq, Eq, PartialOrd, Debug, Clone)]
pub struct DateTime {
    pub value: ChronoDateTime<FixedOffset>,
}

impl DateTime {
    pub const fn from_chrono_datetime(datetime: ChronoDateTime<FixedOffset>) -> Self {
        Self { value: datetime }
    }

    pub const fn to_chrono_datetime(&self) -> ChronoDateTime<FixedOffset> {
        self.value
    }
}

impl Default for DateTime {
    fn default() -> Self {
        Self {
            value: ChronoDateTime::parse_from_rfc3339("0001-01-01T00:00:00Z")
                .expect("fixed default RFC3339 timestamp is valid"),
        }
    }
}

impl FromStr for DateTime {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let tz_provided =
            trimmed.ends_with('Z') || trimmed.contains('+') || trimmed.matches('-').count() == 3;
        if tz_provided {
            ChronoDateTime::parse_from_rfc3339(trimmed).map(|value| Self { value })
        } else {
            ChronoDateTime::parse_from_rfc3339(&format!("{trimmed}Z")).map(|value| Self { value })
        }
    }
}

impl fmt::Display for DateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.value.to_rfc3339())
    }
}
