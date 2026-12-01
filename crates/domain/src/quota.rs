//! Exact quota amounts, windows and freshness. No floating point and no I/O.

/// Non-production fixture binding. Hub may mark this source verified.
/// It is not a live provider adapter. OQ-007 stays open and E2E-25 stays blocked.
pub const NON_PRODUCTION_FIXTURE_SOURCE: &str = "aw.fixture.quota.nonproduction";

pub const FIVE_HOUR_MINUTES: i64 = 300;
pub const WEEKLY_MINUTES: i64 = 10_080;
pub const FIVE_HOUR_SECONDS: i64 = 18_000;
pub const WEEKLY_SECONDS: i64 = 604_800;

const WINDOW_KINDS: &[&str] = &[
    "five_hour",
    "weekly",
    "daily",
    "monthly",
    "rolling",
    "fixed",
    "custom",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AmountError {
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowError {
    Kind,
    Semantics,
    Binding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Amount {
    unscaled: String,
    scale: u8,
}

impl Amount {
    pub fn canonical(&self) -> String {
        if self.scale == 0 {
            return self.unscaled.clone();
        }
        let scale = usize::from(self.scale);
        let digits = if self.unscaled.len() <= scale {
            format!("{:0>width$}", self.unscaled, width = scale)
        } else {
            self.unscaled.clone()
        };
        let split = digits.len() - scale;
        let (int_part, frac) = digits.split_at(split);
        let int_part = if int_part.is_empty() { "0" } else { int_part };
        format!("{int_part}.{frac}")
    }

    pub fn is_zero(&self) -> bool {
        self.unscaled == "0"
    }

    pub fn cmp_amount(&self, other: &Amount) -> std::cmp::Ordering {
        let scale = self.scale.max(other.scale);
        cmp_digits(&self.scaled(scale), &other.scaled(scale))
    }

    pub fn checked_add(&self, other: &Amount) -> Option<Amount> {
        let scale = self.scale.max(other.scale);
        let sum = add_digits(&self.scaled(scale), &other.scaled(scale));
        if exceeds_domain(&sum, scale) {
            return None;
        }
        Some(normalize(sum, scale))
    }

    pub fn checked_mul_u32(&self, factor: u32) -> Option<Amount> {
        if factor == 0 || self.is_zero() {
            return Some(normalize("0".to_owned(), 0));
        }
        let product = mul_digits(&self.unscaled, factor);
        if exceeds_domain(&product, self.scale) {
            return None;
        }
        Some(normalize(product, self.scale))
    }

    fn scaled(&self, scale: u8) -> String {
        let mut out = self.unscaled.clone();
        for _ in self.scale..scale {
            out.push('0');
        }
        out
    }
}

pub fn parse_amount(raw: &str) -> Result<Amount, AmountError> {
    if raw.is_empty()
        || raw.len() > 40
        || raw
            .as_bytes()
            .iter()
            .any(|byte| *byte == b'e' || *byte == b'E' || *byte == b'+' || *byte == b'-')
    {
        return Err(AmountError::Rejected);
    }
    let (int_part, frac) = match raw.split_once('.') {
        Some((int_part, frac)) => (int_part, Some(frac)),
        None => (raw, None),
    };
    if int_part.is_empty()
        || int_part.len() > 24
        || !int_part.bytes().all(|byte| byte.is_ascii_digit())
        || (int_part.len() > 1 && int_part.starts_with('0'))
    {
        return Err(AmountError::Rejected);
    }
    let frac = match frac {
        Some(frac)
            if !frac.is_empty()
                && frac.len() <= 12
                && frac.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            frac
        }
        Some(_) => return Err(AmountError::Rejected),
        None => "",
    };
    let mut unscaled = String::with_capacity(int_part.len() + frac.len());
    unscaled.push_str(int_part);
    unscaled.push_str(frac);
    Ok(normalize(unscaled, u8::try_from(frac.len()).unwrap_or(255)))
}

pub struct AmountSet<'a> {
    pub used: Option<&'a Amount>,
    pub limit: Option<&'a Amount>,
    pub remaining: Option<&'a Amount>,
    pub utilization: Option<&'a Amount>,
    pub overage: bool,
}

/// Reject amounts that contradict an identity the source actually supplied.
/// Null quantities stay out of the identity. Above-limit use needs an overage basis.
pub fn amounts_match(set: &AmountSet<'_>) -> bool {
    if let (Some(remaining), Some(limit)) = (set.remaining, set.limit)
        && remaining.cmp_amount(limit).is_gt()
    {
        return false;
    }
    if let (Some(used), Some(limit)) = (set.used, set.limit)
        && used.cmp_amount(limit).is_gt()
        && !set.overage
    {
        return false;
    }
    if let (Some(used), Some(remaining), Some(limit)) = (set.used, set.remaining, set.limit) {
        if used.cmp_amount(limit).is_gt() {
            if !set.overage || !remaining.is_zero() {
                return false;
            }
        } else if used
            .checked_add(remaining)
            .is_none_or(|sum| sum.cmp_amount(limit).is_ne())
        {
            return false;
        }
    }
    if let Some(utilization) = set.utilization {
        let hundred = parse_amount("100").expect("one hundred");
        if utilization.cmp_amount(&hundred).is_gt() && !set.overage {
            return false;
        }
        if let (Some(used), Some(limit)) = (set.used, set.limit) {
            if limit.is_zero() {
                return utilization.is_zero() && used.is_zero();
            }
            if !product_matches(utilization, limit, used) {
                return false;
            }
        }
    }
    true
}

fn product_matches(utilization: &Amount, limit: &Amount, used: &Amount) -> bool {
    let left = match mul_amount(utilization, limit) {
        Some(value) => value,
        None => return false,
    };
    let right = match used.checked_mul_u32(100) {
        Some(value) => value,
        None => return false,
    };
    left.cmp_amount(&right).is_eq()
}

fn mul_amount(left: &Amount, right: &Amount) -> Option<Amount> {
    let scale = left.scale.checked_add(right.scale)?;
    let product = mul_digit_strings(&left.unscaled, &right.unscaled)?;
    if exceeds_domain(&product, scale) {
        return None;
    }
    Some(normalize(product, scale))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MappedWindow {
    Known(&'static str),
    Unknown,
}

/// Map 300 and 10080 minutes only when the source ties that duration to the limit.
pub fn map_duration_minutes(minutes: i64, tied_to_limit_identity: bool) -> MappedWindow {
    if !tied_to_limit_identity {
        return MappedWindow::Unknown;
    }
    match minutes {
        FIVE_HOUR_MINUTES => MappedWindow::Known("five_hour"),
        WEEKLY_MINUTES => MappedWindow::Known("weekly"),
        _ => MappedWindow::Unknown,
    }
}

pub fn reconcile_window(
    declared: &str,
    duration_seconds: Option<i64>,
    tied_to_limit_identity: bool,
) -> Result<&'static str, WindowError> {
    let known = WINDOW_KINDS
        .iter()
        .copied()
        .find(|kind| *kind == declared)
        .ok_or(WindowError::Kind)?;
    let mut resolved = known;
    if let Some(seconds) = duration_seconds {
        if !(1..=315_576_000).contains(&seconds) {
            return Err(WindowError::Binding);
        }
        if seconds % 60 == 0 {
            match map_duration_minutes(seconds / 60, tied_to_limit_identity) {
                MappedWindow::Known(mapped) if mapped != known => {
                    if matches!(known, "custom" | "rolling" | "fixed") {
                        resolved = mapped;
                    } else {
                        return Err(WindowError::Binding);
                    }
                }
                MappedWindow::Known(_) | MappedWindow::Unknown => {}
            }
        }
        if resolved == "five_hour" && seconds != FIVE_HOUR_SECONDS {
            return Err(WindowError::Binding);
        }
        if resolved == "weekly" && seconds != WEEKLY_SECONDS {
            return Err(WindowError::Binding);
        }
    }
    Ok(resolved)
}

pub fn validate_semantics(
    semantics: &str,
    duration_seconds: Option<i64>,
    reset_present: bool,
) -> Result<&'static str, WindowError> {
    match semantics {
        "fixed" if duration_seconds.is_some() && reset_present => Ok("fixed"),
        "rolling" if duration_seconds.is_some() && !reset_present => Ok("rolling"),
        "unknown" if !reset_present => Ok("unknown"),
        "fixed" | "rolling" | "unknown" => Err(WindowError::Semantics),
        _ => Err(WindowError::Semantics),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Freshness {
    Fresh,
    Stale,
    Unknown,
}

/// `fresh_until` null or not strictly after `now` is not fresh. Stale is never current.
pub fn classify_freshness(fresh_until_unix: Option<i64>, now_unix: i64) -> Freshness {
    match fresh_until_unix {
        Some(until) if until > now_unix => Freshness::Fresh,
        Some(_) => Freshness::Stale,
        None => Freshness::Unknown,
    }
}

pub fn fresh_is_current(freshness: Freshness) -> bool {
    matches!(freshness, Freshness::Fresh)
}

pub fn derive_confidence(
    source_kind: &str,
    source_ref: &str,
    submitted: &str,
) -> Option<&'static str> {
    if !matches!(submitted, "reported" | "estimated" | "unknown") {
        return None;
    }
    Some(match source_kind {
        "manual" => "reported",
        "estimate" => "estimated",
        "official_api" | "documented_output" | "supported_adapter"
            if source_ref == NON_PRODUCTION_FIXTURE_SOURCE =>
        {
            "verified"
        }
        "official_api" | "documented_output" | "supported_adapter" => match submitted {
            "estimated" => "estimated",
            "unknown" => "unknown",
            _ => "reported",
        },
        _ => return None,
    })
}

pub fn derive_availability(
    verified: bool,
    manual_or_estimate: bool,
    rate_limited: bool,
    limit_known: bool,
    remaining_zero: Option<bool>,
    submitted: &str,
) -> Option<&'static str> {
    if !matches!(
        submitted,
        "available" | "near_limit" | "exhausted" | "unknown" | "unavailable_source"
    ) {
        return None;
    }
    if manual_or_estimate && submitted == "exhausted" {
        return None;
    }
    if rate_limited && !limit_known {
        return Some("unknown");
    }
    if verified && limit_known && remaining_zero == Some(true) {
        return Some("exhausted");
    }
    if verified && remaining_zero == Some(false) {
        return Some(if submitted == "near_limit" {
            "near_limit"
        } else {
            "available"
        });
    }
    if submitted == "exhausted" && !verified {
        return Some("unknown");
    }
    if submitted == "exhausted" && verified && remaining_zero != Some(true) {
        return Some("unknown");
    }
    Some(match submitted {
        "available" => "available",
        "near_limit" => "near_limit",
        "unknown" => "unknown",
        "unavailable_source" => "unavailable_source",
        _ => "unknown",
    })
}

pub struct FingerprintParts<'a> {
    pub source_identity: &'a str,
    pub pool_id: &'a str,
    pub metric: &'a str,
    pub window_kind: &'a str,
    pub window_semantics: &'a str,
    pub duration_seconds: Option<i64>,
    pub observed_at: &'a str,
    pub used: Option<&'a str>,
    pub limit: Option<&'a str>,
    pub remaining: Option<&'a str>,
    pub utilization: Option<&'a str>,
}

pub fn observation_fingerprint(parts: &FingerprintParts<'_>) -> Result<String, AmountError> {
    Ok(format!(
        "aw/quota-observation/v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        parts.source_identity,
        parts.pool_id,
        parts.metric,
        parts.window_kind,
        parts.window_semantics,
        parts
            .duration_seconds
            .map(|value| value.to_string())
            .unwrap_or_default(),
        parts.observed_at,
        canonical_optional(parts.used)?,
        canonical_optional(parts.limit)?,
        canonical_optional(parts.remaining)?,
        canonical_optional(parts.utilization)?,
    ))
}

fn canonical_optional(raw: Option<&str>) -> Result<String, AmountError> {
    match raw {
        Some(raw) => Ok(parse_amount(raw)?.canonical()),
        None => Ok(String::new()),
    }
}

pub fn identifier(value: &str, max: usize) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= max
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

pub fn bounded_text(value: &str, max_chars: usize) -> bool {
    let count = value.chars().count();
    (1..=max_chars).contains(&count) && !value.chars().any(|ch| ch.is_control())
}

fn normalize(unscaled: String, scale: u8) -> Amount {
    let mut unscaled = unscaled;
    let mut scale = scale;
    while scale > 0 && unscaled.ends_with('0') {
        unscaled.pop();
        scale -= 1;
    }
    let trimmed = unscaled.trim_start_matches('0');
    let unscaled = if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    };
    if unscaled == "0" {
        scale = 0;
    }
    Amount { unscaled, scale }
}

fn exceeds_domain(unscaled: &str, scale: u8) -> bool {
    if unscaled == "0" {
        return false;
    }
    let scale = usize::from(scale);
    let int_len = if unscaled.len() > scale {
        unscaled.len() - scale
    } else {
        1
    };
    int_len > 24
}

fn cmp_digits(left: &str, right: &str) -> std::cmp::Ordering {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    let left = if left.is_empty() { "0" } else { left };
    let right = if right.is_empty() { "0" } else { right };
    left.len().cmp(&right.len()).then(left.cmp(right))
}

fn add_digits(left: &str, right: &str) -> String {
    let lb = left.as_bytes();
    let rb = right.as_bytes();
    let mut index_left = lb.len();
    let mut index_right = rb.len();
    let mut carry = 0u16;
    let mut out = Vec::new();
    while index_left > 0 || index_right > 0 || carry > 0 {
        let mut sum = carry;
        if index_left > 0 {
            index_left -= 1;
            sum += u16::from(lb[index_left] - b'0');
        }
        if index_right > 0 {
            index_right -= 1;
            sum += u16::from(rb[index_right] - b'0');
        }
        out.push(b'0' + u8::try_from(sum % 10).unwrap_or(b'0'));
        carry = sum / 10;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_else(|_| "0".to_owned())
}

fn mul_digits(digits: &str, factor: u32) -> String {
    let mut carry = 0u64;
    let mut out = Vec::new();
    for byte in digits.as_bytes().iter().rev() {
        let prod = u64::from(byte - b'0') * u64::from(factor) + carry;
        out.push(b'0' + u8::try_from(prod % 10).unwrap_or(b'0'));
        carry = prod / 10;
    }
    while carry > 0 {
        out.push(b'0' + u8::try_from(carry % 10).unwrap_or(b'0'));
        carry /= 10;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_else(|_| "0".to_owned())
}

fn mul_digit_strings(left: &str, right: &str) -> Option<String> {
    if left == "0" || right == "0" {
        return Some("0".to_owned());
    }
    let mut total = "0".to_owned();
    for (place, byte) in right.as_bytes().iter().rev().enumerate() {
        let digit = u32::from(byte - b'0');
        if digit == 0 {
            continue;
        }
        let mut part = mul_digits(left, digit);
        for _ in 0..place {
            part.push('0');
        }
        total = add_digits(&total, &part);
        if total.len() > 80 {
            return None;
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_strings_reject_floats_and_out_of_domain_values() {
        assert_eq!(parse_amount("10.50").unwrap().canonical(), "10.5");
        assert_eq!(
            parse_amount("0.000000000001").unwrap().canonical(),
            "0.000000000001"
        );
        assert_eq!(parse_amount("1.0").unwrap().canonical(), "1");
        assert!(parse_amount("0").unwrap().is_zero());
        for rejected in [
            "-1",
            "1e2",
            "1.1234567890123",
            "00.1",
            "1000000000000000000000000",
            "+1",
            "",
            "1.",
            ".5",
            "nan",
            "Infinity",
        ] {
            assert!(parse_amount(rejected).is_err(), "{rejected}");
        }
        assert!(parse_amount("999999999999999999999999").is_ok());
        let used = parse_amount("2.5").unwrap();
        let remaining = parse_amount("7.5").unwrap();
        let limit = parse_amount("10").unwrap();
        assert!(amounts_match(&AmountSet {
            used: Some(&used),
            limit: Some(&limit),
            remaining: Some(&remaining),
            utilization: None,
            overage: false,
        }));
        let wrong = parse_amount("7").unwrap();
        assert!(!amounts_match(&AmountSet {
            used: Some(&used),
            limit: Some(&limit),
            remaining: Some(&wrong),
            utilization: None,
            overage: false,
        }));
        let over = parse_amount("101").unwrap();
        assert!(!amounts_match(&AmountSet {
            used: None,
            limit: None,
            remaining: None,
            utilization: Some(&over),
            overage: false,
        }));
    }

    #[test]
    fn duration_maps_only_when_tied_to_the_limit_identity() {
        assert_eq!(
            map_duration_minutes(300, true),
            MappedWindow::Known("five_hour")
        );
        assert_eq!(
            map_duration_minutes(10_080, true),
            MappedWindow::Known("weekly")
        );
        assert_eq!(map_duration_minutes(300, false), MappedWindow::Unknown);
        assert_eq!(map_duration_minutes(10_080, false), MappedWindow::Unknown);
        assert_eq!(map_duration_minutes(15, true), MappedWindow::Unknown);
        assert_eq!(
            reconcile_window("custom", Some(FIVE_HOUR_SECONDS), true).unwrap(),
            "five_hour"
        );
        assert_eq!(
            reconcile_window("custom", Some(FIVE_HOUR_SECONDS), false).unwrap(),
            "custom"
        );
        assert!(reconcile_window("five_hour", Some(60), true).is_err());
        assert_eq!(
            validate_semantics("rolling", Some(FIVE_HOUR_SECONDS), false).unwrap(),
            "rolling"
        );
        assert!(validate_semantics("fixed", Some(FIVE_HOUR_SECONDS), false).is_err());
        assert!(validate_semantics("rolling", Some(FIVE_HOUR_SECONDS), true).is_err());
    }

    #[test]
    fn fingerprint_uses_normalized_amounts_and_freshness_never_treats_stale_as_current() {
        let mut parts = FingerprintParts {
            source_identity: "official_api/aw.fixture.quota.nonproduction",
            pool_id: "pool",
            metric: "tokens",
            window_kind: "five_hour",
            window_semantics: "rolling",
            duration_seconds: Some(FIVE_HOUR_SECONDS),
            observed_at: "2026-12-01T00:00:00.000000Z",
            used: Some("1.0"),
            limit: Some("10"),
            remaining: Some("9.00"),
            utilization: None,
        };
        let first = observation_fingerprint(&parts).unwrap();
        parts.used = Some("1");
        parts.remaining = Some("9");
        assert_eq!(observation_fingerprint(&parts).unwrap(), first);
        parts.observed_at = "2026-12-01T00:00:01.000000Z";
        assert_ne!(observation_fingerprint(&parts).unwrap(), first);
        assert!(
            observation_fingerprint(&FingerprintParts {
                used: Some("-1"),
                ..parts
            })
            .is_err()
        );
        assert_eq!(classify_freshness(None, 10), Freshness::Unknown);
        assert_eq!(classify_freshness(Some(10), 10), Freshness::Stale);
        assert_eq!(classify_freshness(Some(9), 10), Freshness::Stale);
        assert_eq!(classify_freshness(Some(11), 10), Freshness::Fresh);
        assert!(!fresh_is_current(Freshness::Stale));
        assert!(!fresh_is_current(Freshness::Unknown));
        assert!(fresh_is_current(Freshness::Fresh));
        assert_eq!(
            derive_confidence("manual", NON_PRODUCTION_FIXTURE_SOURCE, "estimated").unwrap(),
            "reported"
        );
        assert_eq!(
            derive_confidence("official_api", NON_PRODUCTION_FIXTURE_SOURCE, "reported").unwrap(),
            "verified"
        );
        assert_eq!(
            derive_confidence("official_api", "other-source", "reported").unwrap(),
            "reported"
        );
        assert_eq!(
            derive_availability(true, false, true, false, None, "exhausted").unwrap(),
            "unknown"
        );
        assert_eq!(
            derive_availability(true, false, false, true, Some(true), "available").unwrap(),
            "exhausted"
        );
        assert!(derive_availability(false, true, false, true, Some(true), "exhausted").is_none());
    }
}
