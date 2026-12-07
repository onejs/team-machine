use anyhow::{Result, bail};

pub fn parse_duration_ms(value: &str) -> Result<u64> {
    let value = value.trim();
    if value.is_empty() {
        bail!("duration is empty");
    }

    // compound forms such as `4h30m` sum their parts
    let mut total = 0_u64;
    let mut rest = value;
    while !rest.is_empty() {
        let digits = rest
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            bail!("duration `{value}` is missing a number");
        }
        let number: u64 = rest[..digits]
            .parse()
            .map_err(|_| anyhow::anyhow!("duration `{value}` has an invalid number"))?;
        rest = &rest[digits..];
        let unit_len = rest
            .find(|ch: char| ch.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        if unit.is_empty() && !rest.is_empty() {
            bail!("duration `{value}` is missing a unit");
        }
        let multiplier = match unit {
            "ms" => 1,
            "" | "s" | "sec" | "secs" => 1_000,
            "m" | "min" | "mins" => 60_000,
            "h" | "hr" | "hrs" => 60 * 60_000,
            "d" | "day" | "days" => 24 * 60 * 60_000,
            "w" | "wk" | "wks" => 7 * 24 * 60 * 60_000,
            _ => bail!("duration `{value}` uses unsupported unit `{unit}`"),
        };
        total = total.saturating_add(number.saturating_mul(multiplier));
    }
    Ok(total)
}
