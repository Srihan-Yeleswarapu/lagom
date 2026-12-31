// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! Shared pure helpers for the M4 stdlib batteries.
//! The interpreter and the native runtime both call these functions, so their
//! parsing, formatting, environment, and clock behavior cannot drift apart.

/// Parse CSV text into rows of cells. Quoted fields may hold commas, newlines,
/// and doubled quotes; malformed quoting fails with a line-numbered message.
pub fn parse_csv_text(text: &str) -> Result<Vec<Vec<String>>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    loop {
        let mut field = String::new();
        if i < chars.len() && chars[i] == '"' {
            let start_line = line;
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '"' {
                    if i + 1 < chars.len() && chars[i + 1] == '"' {
                        field.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    if c == '\n' || (c == '\r' && !(i + 1 < chars.len() && chars[i + 1] == '\n')) {
                        line += 1;
                    }
                    field.push(c);
                    i += 1;
                }
            }
            if !closed {
                return Err(format!(
                    "unterminated quoted field starting on line {start_line}"
                ));
            }
            if i < chars.len() && chars[i] != ',' && chars[i] != '\n' && chars[i] != '\r' {
                return Err(format!(
                    "unexpected text after a closing quote on line {line}"
                ));
            }
        } else {
            while i < chars.len() {
                let c = chars[i];
                if c == ',' || c == '\n' || c == '\r' {
                    break;
                }
                if c == '"' {
                    return Err(format!(
                        "a quote can only start a quoted field on line {line}"
                    ));
                }
                field.push(c);
                i += 1;
            }
        }
        row.push(field);
        if i >= chars.len() {
            rows.push(row);
            break;
        }
        match chars[i] {
            ',' => {
                i += 1;
            }
            '\r' => {
                i += 1;
                if i < chars.len() && chars[i] == '\n' {
                    i += 1;
                }
                line += 1;
                rows.push(std::mem::take(&mut row));
                if i >= chars.len() {
                    break;
                }
            }
            '\n' => {
                i += 1;
                line += 1;
                rows.push(std::mem::take(&mut row));
                if i >= chars.len() {
                    break;
                }
            }
            _ => unreachable!("CSV field loop stops only at separators"),
        }
    }
    Ok(rows)
}

fn escape_csv_cell(cell: &str) -> String {
    if !cell.contains([',', '"', '\n', '\r']) {
        return cell.to_string();
    }
    let mut out = String::with_capacity(cell.len() + 2);
    out.push('"');
    for c in cell.chars() {
        if c == '"' {
            out.push('"');
        }
        out.push(c);
    }
    out.push('"');
    out
}

pub fn format_csv_rows(rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&escape_csv_cell(cell));
        }
        out.push('\n');
    }
    out
}

pub fn environment_variable(name: &str) -> Option<String> {
    #[cfg(target_family = "wasm")]
    {
        let _ = name;
        None
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::var(name).ok()
    }
}

pub fn environment_variables() -> Vec<(String, String)> {
    #[cfg(target_family = "wasm")]
    {
        Vec::new()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut pairs: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        pairs
    }
}

#[cfg(not(target_family = "wasm"))]
pub fn current_time_millis() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

#[cfg(not(target_family = "wasm"))]
pub fn monotonic_time_millis() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// Format milliseconds since the Unix epoch as ISO-8601 UTC text.
pub fn format_utc_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    let year_text = if year < 0 {
        format!("-{:04}", -year)
    } else {
        format!("{year:04}")
    };
    format!("{year_text}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parse_and_format_agree_and_report_bad_quotes() {
        let rows = parse_csv_text("name,note\r\nAda,\"hello, world\"\r\n\"multi\nline\",\"say \"\"hi\"\"\"\r\n")
            .expect("valid CSV");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], vec!["name", "note"]);
        assert_eq!(rows[1], vec!["Ada", "hello, world"]);
        assert_eq!(rows[2][0], "multi\nline");
        assert_eq!(rows[2][1], "say \"hi\"");
        assert_eq!(
            format_csv_rows(&rows),
            "name,note\nAda,\"hello, world\"\n\"multi\nline\",\"say \"\"hi\"\"\"\n"
        );
        assert!(parse_csv_text("").unwrap().is_empty());
        assert!(parse_csv_text("\"one\rone\"oops")
            .unwrap_err()
            .contains("closing quote on line 2"));
        assert!(parse_csv_text("\"open")
            .unwrap_err()
            .contains("unterminated quoted field starting on line 1"));
        assert!(parse_csv_text("a,b\"c")
            .unwrap_err()
            .contains("quote can only start a quoted field on line 1"));
    }

    #[test]
    fn utc_formatting_handles_epoch_edges_and_before_epoch() {
        assert_eq!(format_utc_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc_millis(1767225600000), "2026-01-01T00:00:00.000Z");
        assert_eq!(format_utc_millis(1709164800000), "2024-02-29T00:00:00.000Z");
        assert_eq!(format_utc_millis(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn environment_snapshot_is_sorted_and_round_trips_a_listed_key() {
        let pairs = environment_variables();
        assert!(pairs.windows(2).all(|w| w[0].0 <= w[1].0));
        if let Some((key, value)) = pairs.first() {
            assert_eq!(environment_variable(key).as_deref(), Some(value.as_str()));
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn clocks_are_sane_and_monotonic_does_not_go_backwards() {
        assert!(current_time_millis() > 0, "the wall clock must be after the epoch");
        let first = monotonic_time_millis();
        let second = monotonic_time_millis();
        assert!(first >= 0 && second >= first);
    }
}
