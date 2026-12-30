//! Parsers for the text parameters of the FloodLens tools.
//!
//! RustGIS tool parameters are flat (text, numbers, choices, files), so lists, matrices and
//! standardization rules are typed as text. Each parser returns a message naming what is
//! wrong instead of guessing.

use serde_json::{Value, json};

/// Splits `a, b; c` into trimmed, non-empty names.
pub fn names(text: &str) -> Vec<String> {
    text.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parses one number, allowing a fraction such as `1/3`.
pub fn number(token: &str) -> Result<f64, String> {
    let token = token.trim();
    let value = match token.split_once('/') {
        Some((top, bottom)) => {
            let top: f64 = top
                .trim()
                .parse()
                .map_err(|_| format!("'{token}' is not a number"))?;
            let bottom: f64 = bottom
                .trim()
                .parse()
                .map_err(|_| format!("'{token}' is not a number"))?;
            if bottom == 0.0 {
                return Err(format!("'{token}' divides by zero"));
            }
            top / bottom
        }
        None => token
            .parse()
            .map_err(|_| format!("'{token}' is not a number"))?,
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(format!("'{token}' is not finite"))
    }
}

/// Parses `1.5, 2; 3` (commas, semicolons or spaces) into numbers.
pub fn numbers(text: &str) -> Result<Vec<f64>, String> {
    text.split([',', ';', ' ', '\t', '\n'])
        .filter(|token| !token.trim().is_empty())
        .map(number)
        .collect()
}

/// Parses a square matrix written as a JSON array (`[[1, 3], [1/3, 1]]` is not JSON, so JSON
/// entries must be numbers) or as rows separated by `;` or new lines, with entries separated by
/// commas or spaces and fractions allowed: `1 3; 1/3 1`.
pub fn matrix(text: &str) -> Result<Vec<Vec<f64>>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("The pairwise matrix is empty.".into());
    }
    let rows: Vec<Vec<f64>> = if trimmed.starts_with('[') {
        let json: Value = serde_json::from_str(trimmed)
            .map_err(|error| format!("The matrix JSON is invalid: {error}"))?;
        let rows = json
            .as_array()
            .ok_or("The matrix JSON must be an array of rows.")?;
        rows.iter()
            .map(|row| {
                row.as_array()
                    .ok_or_else(|| "Every matrix row must be an array.".to_string())?
                    .iter()
                    .map(|value| {
                        value
                            .as_f64()
                            .ok_or_else(|| "Every matrix entry must be a number.".to_string())
                    })
                    .collect()
            })
            .collect::<Result<_, String>>()?
    } else {
        trimmed
            .split([';', '\n'])
            .map(str::trim)
            .filter(|row| !row.is_empty())
            .map(|row| numbers(row).map_err(|error| format!("Matrix row '{row}': {error}")))
            .collect::<Result<_, String>>()?
    };
    let n = rows.len();
    if let Some(row) = rows.iter().position(|row| row.len() != n) {
        return Err(format!(
            "The matrix must be square: it has {n} rows but row {} has {} entries.",
            row + 1,
            rows[row].len()
        ));
    }
    Ok(rows)
}

/// Parses one standardization rule per criterion, separated by `;` or new lines, into the
/// `floodlens_core` form:
///
/// - `minmax MIN MAX higher` or `minmax MIN MAX lower`, optionally followed by `clamp`:
///   `higher` means higher raw values are more susceptible.
/// - `categorical 1=0.2, 2=0.6, 3=1` (`:` also separates a value from its score).
///
/// A JSON array of `floodlens_core` standardization objects is also accepted.
pub fn rules(text: &str, expected: usize) -> Result<Vec<Value>, String> {
    let trimmed = text.trim();
    let rules: Vec<Value> = if trimmed.starts_with('[') {
        let json: Value = serde_json::from_str(trimmed)
            .map_err(|error| format!("The standardization JSON is invalid: {error}"))?;
        json.as_array()
            .ok_or("The standardization JSON must be an array.")?
            .clone()
    } else {
        trimmed
            .split([';', '\n'])
            .map(str::trim)
            .filter(|rule| !rule.is_empty())
            .enumerate()
            .map(|(index, rule)| {
                rule_value(rule).map_err(|error| format!("Rule {} ('{rule}'): {error}", index + 1))
            })
            .collect::<Result<_, String>>()?
    };
    if rules.len() != expected {
        return Err(format!(
            "There are {} standardization rules for {expected} criterion rasters; give one rule per raster, in order.",
            rules.len()
        ));
    }
    Ok(rules)
}

fn rule_value(rule: &str) -> Result<Value, String> {
    let (method, rest) = rule.split_once(char::is_whitespace).unwrap_or((rule, ""));
    match method.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "minmax" => {
            let words: Vec<&str> = rest
                .split([' ', '\t', ','])
                .filter(|word| !word.is_empty())
                .collect();
            let (bounds, flags) = words.split_at(words.len().min(2));
            if bounds.len() != 2 {
                return Err(
                    "minmax needs a minimum and a maximum, such as 'minmax 0 500 lower'.".into(),
                );
            }
            let min = number(bounds[0])?;
            let max = number(bounds[1])?;
            let mut direction = None;
            let mut clamp = false;
            for flag in flags {
                match flag.to_ascii_lowercase().as_str() {
                    "higher" | "benefit" => direction = Some("higher_is_more_susceptible"),
                    "lower" | "cost" => direction = Some("lower_is_more_susceptible"),
                    "clamp" => clamp = true,
                    other => {
                        return Err(format!(
                            "unknown word '{other}'; use higher, lower or clamp."
                        ));
                    }
                }
            }
            let direction = direction.ok_or(
                "say whether 'higher' or 'lower' raw values are more susceptible; it is never assumed.",
            )?;
            Ok(
                json!({"method": "min_max", "min": min, "max": max, "direction": direction, "clamp": clamp}),
            )
        }
        "categorical" | "cat" => {
            let scores = rest
                .split(',')
                .map(str::trim)
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (value, score) = pair
                        .split_once(['=', ':'])
                        .ok_or_else(|| format!("'{pair}' should be value=score"))?;
                    Ok(json!({"value": number(value)?, "score": number(score)?}))
                })
                .collect::<Result<Vec<_>, String>>()?;
            if scores.is_empty() {
                return Err(
                    "categorical needs value=score pairs, such as 'categorical 1=0.2, 2=1'.".into(),
                );
            }
            Ok(json!({"method": "categorical", "scores": scores}))
        }
        other => Err(format!(
            "unknown method '{other}'; use minmax or categorical."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions_and_separators() {
        assert_eq!(numbers("1, 1/4; 2 3").unwrap(), vec![1.0, 0.25, 2.0, 3.0]);
        assert!(number("1/0").is_err());
        assert!(number("abc").is_err());
    }

    #[test]
    fn matrix_text_and_json() {
        let m = matrix("1 3 5; 1/3 1 3\n1/5 1/3 1").unwrap();
        assert_eq!(m.len(), 3);
        assert!((m[1][0] - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!(
            matrix("[[1, 2], [0.5, 1]]").unwrap(),
            vec![vec![1.0, 2.0], vec![0.5, 1.0]]
        );
        assert!(matrix("1 2; 3").unwrap_err().contains("square"));
        assert!(matrix("").is_err());
    }

    #[test]
    fn rules_parse_both_methods() {
        let r = rules("minmax 0 500 lower clamp; categorical 1=0.2, 2:1", 2).unwrap();
        assert_eq!(
            r[0],
            json!({"method": "min_max", "min": 0.0, "max": 500.0, "direction": "lower_is_more_susceptible", "clamp": true})
        );
        assert_eq!(r[1]["scores"][1], json!({"value": 2.0, "score": 1.0}));
    }

    #[test]
    fn rules_refuse_missing_direction_and_wrong_count() {
        assert!(rules("minmax 0 1", 1).unwrap_err().contains("higher"));
        assert!(
            rules("minmax 0 1 higher", 2)
                .unwrap_err()
                .contains("one rule per raster")
        );
        assert!(rules("zscore", 1).unwrap_err().contains("unknown method"));
    }

    #[test]
    fn names_split() {
        assert_eq!(
            names(" Slope, Rainfall;;Distance "),
            vec!["Slope", "Rainfall", "Distance"]
        );
    }
}
