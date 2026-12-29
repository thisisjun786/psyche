// SPDX-License-Identifier: AGPL-3.0-only

/// Sum whole relation objects, never numbers extracted from claim text.
/// A missing quantity, incompatible unit or unrepresentable intermediate
/// leaves the page without a total.
pub(super) fn total(objects: &[&str]) -> Option<String> {
    let (first, rest) = objects.split_first()?;
    let (mut sum, unit) = parse(first)?;
    for object in rest {
        let (value, next_unit) = parse(object)?;
        if next_unit != unit {
            return None;
        }
        let scale = sum.scale.max(value.scale);
        sum = Decimal {
            coefficient: sum.at(scale)?.checked_add(value.at(scale)?)?,
            scale,
        };
    }

    let mut result = sum.render();
    if let Some(unit) = unit {
        result.push(' ');
        result.push_str(unit);
    }
    Some(result)
}

struct Decimal {
    coefficient: i128,
    scale: usize,
}

impl Decimal {
    fn at(&self, scale: usize) -> Option<i128> {
        let places = u32::try_from(scale.checked_sub(self.scale)?).ok()?;
        let factor = 10_i128.checked_pow(places)?;
        self.coefficient.checked_mul(factor)
    }

    fn render(&self) -> String {
        let mut coefficient = self.coefficient;
        let mut scale = self.scale;
        while scale > 0 && coefficient % 10 == 0 {
            coefficient /= 10;
            scale -= 1;
        }
        if scale == 0 {
            return coefficient.to_string();
        }

        // Leave at least one digit before the decimal point.
        let mut digits = format!("{:0width$}", coefficient.unsigned_abs(), width = scale + 1);
        digits.insert(digits.len() - scale, '.');
        if coefficient < 0 {
            digits.insert(0, '-');
        }
        digits
    }
}

fn parse(object: &str) -> Option<(Decimal, Option<&str>)> {
    let mut fields = object.split([' ', '\t']).filter(|field| !field.is_empty());
    let number = fields.next()?;
    let unit = fields.next();
    if fields.next().is_some() || unit.is_some_and(|word| !simple_unit(word)) {
        return None;
    }

    let negative = number.starts_with('-');
    let digits = number.strip_prefix(['+', '-']).unwrap_or(number);
    let (whole, fraction) = match digits.split_once('.') {
        Some((_, "")) => return None,
        Some((whole, fraction)) => (whole, fraction.trim_end_matches('0')),
        None => (digits, ""),
    };
    if whole.is_empty() || fraction.len() > 38 {
        return None;
    }

    // Accumulate with the original sign so i128::MIN is representable.
    let mut coefficient = 0_i128;
    for byte in whole.bytes().chain(fraction.bytes()) {
        if !byte.is_ascii_digit() {
            return None;
        }
        let digit = i128::from(byte - b'0');
        let signed_digit = if negative { -digit } else { digit };
        coefficient = coefficient.checked_mul(10)?.checked_add(signed_digit)?;
    }
    let scale = fraction.len();
    Some((Decimal { coefficient, scale }, unit))
}

fn simple_unit(word: &str) -> bool {
    // A day followed by a month also looks like a quantity.
    const MONTHS: &str = "jan january feb february mar march apr april may jun june jul july \
                          aug august sep sept september oct october nov november dec december";
    word.chars().all(char::is_alphabetic)
        && !MONTHS
            .split_whitespace()
            .any(|m| word.eq_ignore_ascii_case(m))
}

#[cfg(test)]
mod tests {
    use super::total;

    #[test]
    fn aligns_decimal_places_and_preserves_the_unit() {
        assert_eq!(total(&["2.5 km", "3 km"]).as_deref(), Some("5.5 km"));
        assert_eq!(total(&["2 米", "3 米"]).as_deref(), Some("5 米"));
        assert_eq!(
            total(&[" +003 USD ", "-3.0050 USD", "0.001 USD"]).as_deref(),
            Some("-0.004 USD")
        );
        assert_eq!(total(&["0.1", "0.2"]).as_deref(), Some("0.3"));
        assert_eq!(total(&["0.99", "0.01"]).as_deref(), Some("1"));
        assert_eq!(total(&["-0.50", "+0.5"]).as_deref(), Some("0"));
        assert_eq!(
            total(&["9007199254740992", "1"]).as_deref(),
            Some("9007199254740993")
        );
    }

    #[test]
    fn rejects_the_entire_sum_on_any_unit_mismatch() {
        for pair in [["1 m", "2 km"], ["1 L", "2 l"], ["1", "2 m"], ["1 m", "2"]] {
            assert_eq!(total(&pair), None, "{pair:?}");
        }
    }

    #[test]
    fn requires_one_complete_unambiguous_quantity_per_object() {
        assert_eq!(total(&[]), None);
        for object in [
            "",
            " ",
            "+",
            "--1",
            "+-2",
            ".5",
            "1.",
            "1.2.0",
            "1,000",
            "1e3",
            "NaN",
            "inf",
            "2026-12-26",
            "12/26",
            "26 DEC",
            "1 January",
            "12:30",
            "1-3",
            "1 2",
            "2km",
            "1 km/h",
            "2 km today",
            "ran 2 km",
            "1\nkm",
            "1 km²",
            "1.0\0",
        ] {
            assert_eq!(total(&[object]), None, "{object:?}");
        }
        assert_eq!(total(&["1", "invalid", "2"]), None);
    }

    #[test]
    fn accepts_signed_limits_but_never_rounds_or_wraps() {
        let min = i128::MIN.to_string();
        let max = i128::MAX.to_string();
        assert_eq!(total(&[&min]), Some(min.clone()));
        assert_eq!(total(&[&max, &min]).as_deref(), Some("-1"));
        assert_eq!(total(&[&max, "1"]), None);
        assert_eq!(total(&[&min, "-1"]), None);
        assert_eq!(total(&[&format!("{max}0")]), None);
        assert_eq!(total(&[&max, "0.1"]), None);
        assert_eq!(total(&["0.1", &max]), None);
        let tiny = format!("0.{}1", "0".repeat(37));
        assert_eq!(total(&["0", &tiny]), Some(tiny));
        assert_eq!(total(&[&format!("0.{}1", "0".repeat(38))]), None);
    }
}
