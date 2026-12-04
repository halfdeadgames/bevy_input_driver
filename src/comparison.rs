//! How a value a check returned is judged: equality, inequality, ordering, or closeness.

use std::{cmp::Ordering, fmt};

use serde_json::Value;

use crate::checks::json_values_equal;

/// What the `expect` command (and later commands that wait on a value) compares a returned
/// value against.
#[derive(Debug, Clone, PartialEq)]
pub enum Comparison {
    /// The value equals this one. Numbers compare by numeric value, everything else exactly.
    Equals(Value),
    /// The value does not equal this one, by the same rule as [`Comparison::Equals`].
    NotEquals(Value),
    /// The value is text that contains this text, or a list with an item that equals this value
    /// by the same rule as [`Comparison::Equals`]. Text matches case-sensitively.
    Contains(Value),
    /// The value is a number below this bound. Numbers compare as `f64`, so integers above 2^53
    /// may round (`Equals` and `NotEquals` compare integers exactly).
    LessThan(f64),
    /// The value is a number at or below this bound. Compares as `f64`, like [`Self::LessThan`].
    AtMost(f64),
    /// The value is a number above this bound. Compares as `f64`, like [`Self::LessThan`].
    GreaterThan(f64),
    /// The value is a number at or above this bound. Compares as `f64`, like [`Self::LessThan`].
    AtLeast(f64),
    /// The straight-line distance between the value and `expected` is at most `tolerance`. Both
    /// are numbers, or both are lists of numbers with the same length. Numbers compare as `f64`,
    /// so integers above 2^53 may round.
    Within {
        /// The number or list of numbers to measure from.
        expected: Value,
        /// The largest distance that still passes. Finite and at least 0.
        tolerance: f64,
    },
}

impl fmt::Display for Comparison {
    /// Writes what the value must be, such as `at least 3` or `within 0.5 of [14, 3.25]`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Equals(expected) => write!(formatter, "{expected}"),
            Self::NotEquals(expected) => write!(formatter, "not {expected}"),
            Self::Contains(wanted) => write!(formatter, "contains {wanted}"),
            Self::LessThan(bound) => write!(formatter, "less than {bound}"),
            Self::AtMost(bound) => write!(formatter, "at most {bound}"),
            Self::GreaterThan(bound) => write!(formatter, "greater than {bound}"),
            Self::AtLeast(bound) => write!(formatter, "at least {bound}"),
            Self::Within {
                expected,
                tolerance,
            } => write!(formatter, "within {tolerance} of {expected}"),
        }
    }
}

impl Comparison {
    /// Judges `actual`.
    ///
    /// # Errors
    ///
    /// Returns the failure message, such as `expected at least 3, got 2`, when `actual` does not
    /// satisfy the comparison, including when it has the wrong kind (not a number) for it.
    pub fn judge(&self, actual: &Value) -> Result<(), String> {
        let outcome = match self {
            Self::Equals(expected) => judge_plain(json_values_equal(expected, actual)),
            Self::NotEquals(expected) => judge_plain(!json_values_equal(expected, actual)),
            Self::Contains(wanted) => judge_contains(wanted, actual),
            Self::LessThan(bound) => judge_ordering(actual, *bound, &[Ordering::Less]),
            Self::AtMost(bound) => {
                judge_ordering(actual, *bound, &[Ordering::Less, Ordering::Equal])
            }
            Self::GreaterThan(bound) => judge_ordering(actual, *bound, &[Ordering::Greater]),
            Self::AtLeast(bound) => {
                judge_ordering(actual, *bound, &[Ordering::Greater, Ordering::Equal])
            }
            Self::Within {
                expected,
                tolerance,
            } => judge_within(expected, actual, *tolerance),
        };
        outcome.map_err(|detail| match detail {
            Some(detail) => format!("expected {self}, got {actual} ({detail})"),
            None => format!("expected {self}, got {actual}"),
        })
    }
}

// The judge helpers return an optional detail for the message: none when the value simply did not
// match.
fn judge_plain(passed: bool) -> Result<(), Option<String>> {
    if passed { Ok(()) } else { Err(None) }
}

fn judge_contains(wanted: &Value, actual: &Value) -> Result<(), Option<String>> {
    match actual {
        Value::String(text) => match wanted {
            Value::String(part) => judge_plain(text.contains(part.as_str())),
            _ => Err(Some(format!(
                "contains on text needs text to look for; got {}",
                describe_kind(wanted)
            ))),
        },
        Value::Array(items) => {
            judge_plain(items.iter().any(|item| json_values_equal(wanted, item)))
        }
        _ => Err(Some(format!(
            "contains needs text or a list; got {}",
            describe_kind(actual)
        ))),
    }
}

fn describe_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "true or false",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

fn judge_ordering(actual: &Value, bound: f64, accepted: &[Ordering]) -> Result<(), Option<String>> {
    let Some(number) = actual.as_f64() else {
        return Err(Some("ordering needs numbers".to_owned()));
    };
    if number
        .partial_cmp(&bound)
        .is_some_and(|order| accepted.contains(&order))
    {
        Ok(())
    } else {
        Err(None)
    }
}

fn judge_within(expected: &Value, actual: &Value, tolerance: f64) -> Result<(), Option<String>> {
    let distance = straight_line_distance(expected, actual).map_err(Some)?;
    if distance <= tolerance + rounding_margin(expected, actual, tolerance) {
        Ok(())
    } else {
        Err(Some(format!("distance {distance}")))
    }
}

const ROUNDING_MARGIN_EPSILONS: f64 = 4.0;

// Lets a distance that float rounding pushed just past the tolerance still pass, in proportion
// to the largest number involved.
fn rounding_margin(expected: &Value, actual: &Value, tolerance: f64) -> f64 {
    let largest = [expected, actual]
        .into_iter()
        .flat_map(numbers_in)
        .fold(tolerance.abs(), |largest, number| largest.max(number.abs()));
    ROUNDING_MARGIN_EPSILONS * f64::EPSILON * largest
}

fn numbers_in(value: &Value) -> Vec<f64> {
    match value {
        Value::Array(items) => items.iter().filter_map(Value::as_f64).collect(),
        other => other.as_f64().into_iter().collect(),
    }
}

fn as_number(value: &Value) -> Result<f64, String> {
    value
        .as_f64()
        .ok_or_else(|| format!("within needs numbers, got {value}"))
}

// Shared by parsing and any caller that builds `Comparison::Within` by hand.
fn within_expected_problem(expected: &Value) -> Option<String> {
    let usable = match expected {
        Value::Number(_) => true,
        Value::Array(items) => !items.is_empty() && items.iter().all(Value::is_number),
        _ => false,
    };
    (!usable)
        .then(|| format!("within needs equals to be a number or a list of numbers, got {expected}"))
}

// One number: the absolute difference. Two lists: the square root of the summed squared
// differences.
fn straight_line_distance(expected: &Value, actual: &Value) -> Result<f64, String> {
    match (expected, actual) {
        (Value::Array(expected_items), Value::Array(actual_items)) => {
            if expected_items.len() != actual_items.len() {
                return Err(format!(
                    "within needs lists of the same length, got {} and {} numbers",
                    expected_items.len(),
                    actual_items.len()
                ));
            }
            let mut differences = Vec::with_capacity(expected_items.len());
            for (expected_item, actual_item) in expected_items.iter().zip(actual_items) {
                differences.push(as_number(expected_item)? - as_number(actual_item)?);
            }
            Ok(euclidean_length(&differences))
        }
        (Value::Array(expected_items), _) => Err(format!(
            "within needs a list of {} numbers, got {actual}",
            expected_items.len()
        )),
        (_, Value::Array(_)) => Err(format!("within needs a number, got {actual}")),
        _ => Ok((as_number(expected)? - as_number(actual)?).abs()),
    }
}

// Squaring overflows to infinity (or underflows to zero) for very large (or small) differences, so
// those are measured relative to the largest one.
fn euclidean_length(differences: &[f64]) -> f64 {
    let sum_of_squares: f64 = differences
        .iter()
        .map(|difference| difference * difference)
        .sum();
    let all_zero = differences.iter().all(|difference| *difference == 0.0);
    if sum_of_squares.is_finite() && (sum_of_squares > 0.0 || all_zero) {
        return sum_of_squares.sqrt();
    }
    let largest = differences
        .iter()
        .fold(0.0_f64, |largest, difference| largest.max(difference.abs()));
    if !largest.is_finite() {
        return f64::INFINITY;
    }
    let scaled_sum: f64 = differences
        .iter()
        .map(|difference| (difference / largest).powi(2))
        .sum();
    largest * scaled_sum.sqrt()
}

/// The comparison keys of one `expect` command as written, before they are checked and combined
/// into a [`Comparison`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComparisonKeys {
    /// The `equals` key.
    pub equals: Option<Value>,
    /// The `not_equals` key.
    pub not_equals: Option<Value>,
    /// The `contains` key.
    pub contains: Option<Value>,
    /// The `less_than` key.
    pub less_than: Option<f64>,
    /// The `at_most` key.
    pub at_most: Option<f64>,
    /// The `greater_than` key.
    pub greater_than: Option<f64>,
    /// The `at_least` key.
    pub at_least: Option<f64>,
    /// The `within` key, a tolerance that goes with `equals`.
    pub within: Option<f64>,
}

impl ComparisonKeys {
    /// Combines the keys into the one comparison they ask for, or none when no key is given.
    ///
    /// # Errors
    ///
    /// Returns a message naming the keys when two comparison keys are given, when `within` is
    /// given without `equals`, or when `within` is not a finite number of at least 0.
    pub fn comparison(&self) -> Result<Option<Comparison>, String> {
        let candidates = [
            ("equals", self.equals.clone().map(Comparison::Equals)),
            (
                "not_equals",
                self.not_equals.clone().map(Comparison::NotEquals),
            ),
            ("contains", self.contains.clone().map(Comparison::Contains)),
            ("less_than", self.less_than.map(Comparison::LessThan)),
            ("at_most", self.at_most.map(Comparison::AtMost)),
            (
                "greater_than",
                self.greater_than.map(Comparison::GreaterThan),
            ),
            ("at_least", self.at_least.map(Comparison::AtLeast)),
        ];
        let mut given = candidates
            .into_iter()
            .filter_map(|(key, comparison)| comparison.map(|comparison| (key, comparison)));
        let first = given.next();
        if let (Some((first_key, _)), Some((second_key, _))) = (&first, given.next()) {
            return Err(format!(
                "expect takes one comparison, but got both `{first_key}` and `{second_key}`"
            ));
        }
        match (self.within, first) {
            (None, first) => Ok(first.map(|(_, comparison)| comparison)),
            (Some(tolerance), _) if !tolerance.is_finite() || tolerance < 0.0 => Err(format!(
                "expect `within` must be a finite number of at least 0, got {tolerance}"
            )),
            (Some(tolerance), Some((_, Comparison::Equals(expected)))) => {
                match within_expected_problem(&expected) {
                    Some(problem) => Err(problem),
                    None => Ok(Some(Comparison::Within {
                        expected,
                        tolerance,
                    })),
                }
            }
            (Some(_), _) => Err("expect `within` only works together with `equals`".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn failure(comparison: &Comparison, actual: &Value) -> String {
        comparison
            .judge(actual)
            .expect_err("the comparison should fail")
    }

    #[test]
    fn equals_and_not_equals() {
        assert_eq!(Comparison::Equals(json!(5)).judge(&json!(5.0)), Ok(()));
        assert_eq!(
            failure(&Comparison::Equals(json!(5)), &json!(3)),
            "expected 5, got 3"
        );
        assert_eq!(Comparison::NotEquals(json!(0)).judge(&json!(2)), Ok(()));
        assert_eq!(
            failure(&Comparison::NotEquals(json!(0)), &json!(0)),
            "expected not 0, got 0"
        );
        assert_eq!(Comparison::NotEquals(Value::Null).judge(&json!(1)), Ok(()));
        assert_eq!(
            failure(&Comparison::NotEquals(Value::Null), &Value::Null),
            "expected not null, got null"
        );
    }

    #[test]
    fn contains_looks_for_text_in_text() {
        let comparison = Comparison::Contains(json!("Bought"));
        assert_eq!(comparison.judge(&json!("Bought a sword")), Ok(()));
        assert_eq!(
            failure(&comparison, &json!("bought a sword")),
            "expected contains \"Bought\", got \"bought a sword\""
        );
        assert_eq!(Comparison::Contains(json!("")).judge(&json!("x")), Ok(()));
    }

    #[test]
    fn contains_on_text_needs_text_to_look_for() {
        let message = failure(&Comparison::Contains(json!(5)), &json!("a5"));
        assert!(message.contains("contains on text needs text to look for; got a number"));
    }

    #[test]
    fn contains_looks_for_an_item_in_a_list() {
        let items = json!(["axe", 2, [1, 2]]);
        assert_eq!(Comparison::Contains(json!("axe")).judge(&items), Ok(()));
        assert_eq!(Comparison::Contains(json!(2.0)).judge(&items), Ok(()));
        assert_eq!(Comparison::Contains(json!([1, 2])).judge(&items), Ok(()));
        assert_eq!(
            failure(&Comparison::Contains(json!("ax")), &items),
            "expected contains \"ax\", got [\"axe\",2,[1,2]]"
        );
        assert!(Comparison::Contains(json!(1)).judge(&json!([])).is_err());
    }

    #[test]
    fn contains_rejects_other_kinds() {
        let wanted = Comparison::Contains(json!("a"));
        for (actual, kind) in [
            (json!(3), "a number"),
            (json!({"a": 1}), "an object"),
            (json!(true), "true or false"),
            (Value::Null, "null"),
        ] {
            let message = failure(&wanted, &actual);
            assert!(
                message.contains(&format!("contains needs text or a list; got {kind}")),
                "{message}"
            );
        }
    }

    #[test]
    fn keys_give_contains_and_reject_it_with_another_comparison() {
        let contains = ComparisonKeys {
            contains: Some(json!("x")),
            ..keys()
        };
        assert_eq!(
            contains.comparison(),
            Ok(Some(Comparison::Contains(json!("x"))))
        );
        let both = ComparisonKeys {
            contains: Some(json!("x")),
            equals: Some(json!("x")),
            ..keys()
        };
        let message = both.comparison().expect_err("two comparisons");
        assert!(message.contains("`equals`") && message.contains("`contains`"));
        let with_within = ComparisonKeys {
            contains: Some(json!(1)),
            within: Some(1.0),
            ..keys()
        };
        assert!(with_within.comparison().is_err());
    }

    #[test]
    fn ordering_passes_and_fails_at_the_edges() {
        assert_eq!(Comparison::LessThan(3.0).judge(&json!(2)), Ok(()));
        assert!(Comparison::LessThan(3.0).judge(&json!(3)).is_err());
        assert_eq!(Comparison::AtMost(3.0).judge(&json!(3)), Ok(()));
        assert!(Comparison::AtMost(3.0).judge(&json!(3.5)).is_err());
        assert_eq!(Comparison::GreaterThan(3.0).judge(&json!(4)), Ok(()));
        assert!(Comparison::GreaterThan(3.0).judge(&json!(3)).is_err());
        assert_eq!(Comparison::AtLeast(3.0).judge(&json!(3)), Ok(()));
        assert_eq!(
            failure(&Comparison::AtLeast(3.0), &json!(2)),
            "expected at least 3, got 2"
        );
    }

    #[test]
    fn ordering_needs_numbers() {
        assert_eq!(
            failure(&Comparison::AtLeast(3.0), &json!("high")),
            "expected at least 3, got \"high\" (ordering needs numbers)"
        );
        assert!(Comparison::LessThan(1.0).judge(&json!([0])).is_err());
    }

    #[test]
    fn within_passes_on_a_float_rounded_boundary_but_not_a_real_miss() {
        let boundary = Comparison::Within {
            expected: json!(0.4),
            tolerance: 0.3,
        };
        assert_eq!(boundary.judge(&json!(0.1)), Ok(()));
        let miss = Comparison::Within {
            expected: json!(0.4),
            tolerance: 0.3,
        };
        assert!(miss.judge(&json!(0.09)).is_err());
    }

    #[test]
    fn within_on_a_number() {
        let comparison = Comparison::Within {
            expected: json!(10),
            tolerance: 0.5,
        };
        assert_eq!(comparison.judge(&json!(10.5)), Ok(()));
        assert_eq!(comparison.judge(&json!(9.6)), Ok(()));
        assert!(failure(&comparison, &json!(11)).starts_with("expected within 0.5 of 10, got 11"));
    }

    #[test]
    fn within_on_huge_lists_does_not_overflow_the_distance() {
        let comparison = Comparison::Within {
            expected: json!([0.0, 0.0]),
            tolerance: 3e200,
        };
        assert_eq!(comparison.judge(&json!([1e200, 1e200])), Ok(()));
        assert!(comparison.judge(&json!([3e200, 3e200])).is_err());
    }

    #[test]
    fn within_on_a_list_uses_straight_line_distance() {
        let comparison = Comparison::Within {
            expected: json!([0, 0]),
            tolerance: 5.0,
        };
        assert_eq!(comparison.judge(&json!([3, 4])), Ok(()));
        let message = failure(&comparison, &json!([4, 4]));
        assert!(message.starts_with("expected within 5 of [0,0], got [4,4] (distance 5.65"));
    }

    #[test]
    fn within_names_the_gap_in_the_message() {
        let comparison = Comparison::Within {
            expected: json!([14, 3.25]),
            tolerance: 0.5,
        };
        let message = failure(&comparison, &json!([14.9, 3.25]));
        assert!(
            message.starts_with("expected within 0.5 of [14,3.25], got [14.9,3.25] (distance 0.9")
        );
    }

    #[test]
    fn within_rejects_mismatched_lengths_and_non_numbers() {
        let comparison = Comparison::Within {
            expected: json!([1, 2]),
            tolerance: 1.0,
        };
        assert!(failure(&comparison, &json!([1])).contains("same length"));
        assert!(failure(&comparison, &json!([1, "two"])).contains("needs numbers, got \"two\""));
        assert!(failure(&comparison, &json!(1)).contains("a list of 2 numbers, got 1"));
        assert!(failure(&comparison, &json!("x")).contains("a list of 2 numbers, got \"x\""));
        let number = Comparison::Within {
            expected: json!(1),
            tolerance: 1.0,
        };
        assert!(failure(&number, &json!([1])).contains("needs a number, got [1]"));
    }

    #[test]
    fn keys_reject_a_within_that_cannot_measure_distance() {
        for expected in [
            json!("x"),
            json!([]),
            json!([1, "y"]),
            json!(null),
            json!(true),
        ] {
            let keys = ComparisonKeys {
                equals: Some(expected),
                within: Some(1.0),
                ..keys()
            };
            let message = keys.comparison().expect_err("within needs numbers");
            assert!(message.contains("a number or a list of numbers"));
        }
    }

    fn keys() -> ComparisonKeys {
        ComparisonKeys::default()
    }

    #[test]
    fn keys_without_a_comparison_give_none() {
        assert_eq!(keys().comparison(), Ok(None));
    }

    #[test]
    fn keys_give_each_comparison() {
        let equals = ComparisonKeys {
            equals: Some(Value::Null),
            ..keys()
        };
        assert_eq!(
            equals.comparison(),
            Ok(Some(Comparison::Equals(Value::Null)))
        );
        let not_equals = ComparisonKeys {
            not_equals: Some(Value::Null),
            ..keys()
        };
        assert_eq!(
            not_equals.comparison(),
            Ok(Some(Comparison::NotEquals(Value::Null)))
        );
        let at_least = ComparisonKeys {
            at_least: Some(3.0),
            ..keys()
        };
        assert_eq!(at_least.comparison(), Ok(Some(Comparison::AtLeast(3.0))));
        let within = ComparisonKeys {
            equals: Some(json!(1)),
            within: Some(0.5),
            ..keys()
        };
        assert_eq!(
            within.comparison(),
            Ok(Some(Comparison::Within {
                expected: json!(1),
                tolerance: 0.5
            }))
        );
    }

    #[test]
    fn keys_reject_two_comparisons() {
        let both = ComparisonKeys {
            equals: Some(json!(1)),
            less_than: Some(2.0),
            ..keys()
        };
        let message = both.comparison().expect_err("two comparisons");
        assert!(message.contains("`equals`") && message.contains("`less_than`"));
    }

    #[test]
    fn keys_reject_a_bad_within() {
        let alone = ComparisonKeys {
            within: Some(1.0),
            ..keys()
        };
        assert!(alone.comparison().is_err());
        let with_ordering = ComparisonKeys {
            at_most: Some(1.0),
            within: Some(1.0),
            ..keys()
        };
        assert!(with_ordering.comparison().is_err());
        let negative = ComparisonKeys {
            equals: Some(json!(1)),
            within: Some(-0.1),
            ..keys()
        };
        assert!(negative.comparison().is_err());
        let infinite = ComparisonKeys {
            equals: Some(json!(1)),
            within: Some(f64::INFINITY),
            ..keys()
        };
        assert!(infinite.comparison().is_err());
    }
}
