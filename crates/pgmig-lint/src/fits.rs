//! Whether a column type holds every value of the type it replaces.
//!
//! Types are compared as the server prints them (`format_type`), with domains followed to their
//! base type and enums compared by label. A pair this module does not know is taken not to fit.

use pgmig_model::{Column, Domain, Enum, Model, QualName};

/// Whether every value of `old` (a column of `before`) is a value of the type of `new` (a column
/// of `after`).
pub(crate) fn column_fits(before: &Model, old: &Column, after: &Model, new: &Column) -> bool {
    let (old_domains, old) = Type::of(old).base(before);
    let (new_domains, new) = Type::of(new).base(after);
    // A domain that constrains its values rejects some the base type has, unless the old type was
    // that domain, or one over it.
    let constrains = |d: &Domain| d.not_null || !d.constraints.is_empty();
    if new_domains.iter().any(|d| constrains(d) && !old_domains.iter().any(|o| o.name == d.name)) {
        return false;
    }
    match (old.labels(before), new.labels(after)) {
        (Some(old), Some(new)) => old.labels.iter().all(|l| new.labels.contains(l)),
        _ => type_fits(old.name, new.name),
    }
}

/// The domains a column's type goes through, outermost first: none when it is not a domain.
pub(crate) fn column_domains<'a>(model: &'a Model, column: &'a Column) -> Vec<&'a Domain> {
    Type::of(column).base(model).0
}

/// The type under a column's domains, as the server prints it.
pub(crate) fn column_base_type<'a>(model: &'a Model, column: &'a Column) -> &'a str {
    Type::of(column).base(model).1.name
}

/// A type by its printed name and the user-defined type it uses, if any.
#[derive(Clone, Copy)]
struct Type<'a> {
    name: &'a str,
    user: Option<&'a QualName>,
}

impl<'a> Type<'a> {
    fn of(column: &'a Column) -> Type<'a> {
        Type { name: &column.type_name, user: column.type_ref.as_ref() }
    }

    /// The type under its domains, and those domains. An array of a domain is not a domain.
    fn base(mut self, model: &'a Model) -> (Vec<&'a Domain>, Type<'a>) {
        let mut domains = Vec::new();
        while !self.name.ends_with("[]")
            && let Some(domain) = self.user.and_then(|user| model.domains.get(user))
        {
            domains.push(domain);
            self = Type { name: &domain.base_type, user: domain.base_ref.as_ref() };
        }
        (domains, self)
    }

    /// The enum this type is.
    fn labels(self, model: &'a Model) -> Option<&'a Enum> {
        if self.name.ends_with("[]") { None } else { self.user.and_then(|user| model.enums.get(user)) }
    }
}

fn type_fits(old: &str, new: &str) -> bool {
    if old == new {
        return true;
    }
    if let Some(new_element) = new.strip_suffix("[]") {
        return old.strip_suffix("[]").is_some_and(|old_element| type_fits(old_element, new_element));
    }
    if let Some(width) = text_width(new) {
        return match width {
            None => true,
            Some(width) => printed_width(old).is_some_and(|w| w <= width),
        };
    }
    number_fits(old, new) || time_fits(old, new) || bits_fit(old, new) || matches!((old, new), ("json", "jsonb") | ("cidr", "inet"))
}

/// `name(n)`: the `n`.
fn argument(t: &str, name: &str) -> Option<u64> {
    t.strip_prefix(name)?.strip_prefix('(')?.strip_suffix(')')?.parse().ok()
}

/// How many characters a text type holds; `Some(None)` for no limit.
fn text_width(t: &str) -> Option<Option<u64>> {
    match t {
        "text" | "character varying" | "bpchar" => Some(None),
        "character" => Some(Some(1)),
        _ => argument(t, "character varying").or_else(|| argument(t, "character")).map(Some),
    }
}

/// The most characters a value of `t` prints as, for the types that have a small limit.
fn printed_width(t: &str) -> Option<u64> {
    match t {
        "boolean" => Some(5),
        "smallint" => Some(6),
        "integer" => Some(11),
        "bigint" => Some(20),
        "uuid" => Some(36),
        _ => text_width(t).flatten(),
    }
}

/// A numeric type by the digits it always holds before and after the decimal point.
#[derive(Clone, Copy)]
enum Number {
    /// Bytes: 2, 4 or 8.
    Int(u8),
    /// Bytes: 4 or 8.
    Float(u8),
    /// `numeric`, or `numeric(p,s)`.
    Decimal(Option<(i64, i64)>),
}

fn number(t: &str) -> Option<Number> {
    Some(match t {
        "smallint" => Number::Int(2),
        "integer" => Number::Int(4),
        "bigint" => Number::Int(8),
        "real" => Number::Float(4),
        "double precision" => Number::Float(8),
        "numeric" => Number::Decimal(None),
        _ => {
            let (precision, scale) = t.strip_prefix("numeric(")?.strip_suffix(')')?.split_once(',')?;
            Number::Decimal(Some((precision.trim().parse().ok()?, scale.trim().parse().ok()?)))
        }
    })
}

fn number_fits(old: &str, new: &str) -> bool {
    let (Some(old), Some(new)) = (number(old), number(new)) else { return false };
    match (old, new) {
        (_, Number::Decimal(None)) => true,
        (Number::Decimal(None), _) => false,
        (Number::Int(a), Number::Int(b)) | (Number::Float(a), Number::Float(b)) => a <= b,
        // A 4-byte float holds integers up to 2^24 exactly, an 8-byte one up to 2^53.
        (Number::Int(a), Number::Float(b)) => a < b,
        (Number::Float(_), Number::Int(_) | Number::Decimal(_)) => false,
        (Number::Int(bytes), Number::Decimal(Some((precision, scale)))) => {
            let digits = match bytes {
                2 => 5,
                4 => 10,
                _ => 19,
            };
            scale >= 0 && precision.saturating_sub(scale) >= digits
        }
        (Number::Decimal(Some((precision, scale))), Number::Int(bytes)) => {
            let digits = match bytes {
                2 => 4,
                4 => 9,
                _ => 18,
            };
            scale <= 0 && precision.saturating_sub(scale) <= digits
        }
        // The decimal digits a float always gives back.
        (Number::Decimal(Some((precision, _))), Number::Float(bytes)) => precision <= if bytes == 4 { 6 } else { 15 },
        (Number::Decimal(Some((p, s))), Number::Decimal(Some((p2, s2)))) => s <= s2 && p.saturating_sub(s) <= p2.saturating_sub(s2),
    }
}

/// `timestamp(3) without time zone` as its family (`timestamp without time zone`) and fractional
/// digits, 6 when it names none.
fn time(t: &str) -> Option<(&'static str, u64)> {
    ["timestamp without time zone", "timestamp with time zone", "time without time zone", "time with time zone"].into_iter().find_map(
        |family| {
            if t == family {
                return Some((family, 6));
            }
            let (word, zone) = family.split_once(' ')?;
            Some((family, argument(t.strip_suffix(zone)?.strip_suffix(' ')?, word)?))
        },
    )
}

fn time_fits(old: &str, new: &str) -> bool {
    if new == "interval" {
        return old.starts_with("interval") || old.starts_with("time ") || old.starts_with("time(");
    }
    if let (Some(a), Some(b)) = (argument(old, "interval"), argument(new, "interval")) {
        return a <= b;
    }
    let Some((new_family, new_digits)) = time(new) else { return false };
    let timestamp = new_family.starts_with("timestamp");
    if old == "date" {
        return timestamp;
    }
    let Some((old_family, old_digits)) = time(old) else { return false };
    // Between the two kinds of timestamp the session's time zone converts; a time with a zone
    // loses it.
    let family = old_family == new_family
        || (timestamp && old_family.starts_with("timestamp"))
        || (old_family == "time without time zone" && new_family == "time with time zone");
    family && old_digits <= new_digits
}

fn bits_fit(old: &str, new: &str) -> bool {
    // `Some(None)` is no limit; a bare `bit` prints as `bit(1)`.
    let width = |t: &str| match t {
        "bit varying" => Some(None),
        _ => argument(t, "bit varying").or_else(|| argument(t, "bit")).map(Some),
    };
    match (width(old), width(new)) {
        (Some(_), Some(None)) => true,
        (Some(Some(a)), Some(Some(b))) => a <= b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_fits_when_it_holds_every_value() {
        for (old, new) in [
            ("smallint", "integer"),
            ("integer", "bigint"),
            ("bigint", "numeric"),
            ("integer", "numeric(10,0)"),
            ("integer", "double precision"),
            ("smallint", "real"),
            ("real", "double precision"),
            ("double precision", "numeric"),
            ("numeric(10,2)", "numeric(12,2)"),
            ("numeric(10,2)", "numeric(12,4)"),
            ("numeric(10,2)", "numeric"),
            ("numeric(9,0)", "integer"),
            ("numeric(15,2)", "double precision"),
            ("character varying(10)", "character varying(20)"),
            ("character varying(10)", "text"),
            ("character(10)", "character varying(10)"),
            ("text", "character varying"),
            ("integer", "text"),
            ("integer", "character varying(11)"),
            ("uuid", "text"),
            ("timestamp(3) without time zone", "timestamp without time zone"),
            ("timestamp without time zone", "timestamp with time zone"),
            ("date", "timestamp with time zone"),
            ("time without time zone", "interval"),
            ("interval(3)", "interval"),
            ("bit(8)", "bit varying(8)"),
            ("json", "jsonb"),
            ("integer[]", "bigint[]"),
            ("integer[]", "text"),
        ] {
            assert!(type_fits(old, new), "{old} -> {new}");
        }
    }

    #[test]
    fn a_type_that_may_lose_a_value_does_not_fit() {
        for (old, new) in [
            ("bigint", "integer"),
            ("integer", "smallint"),
            ("numeric", "bigint"),
            ("integer", "numeric(10,2)"),
            ("bigint", "double precision"),
            ("integer", "real"),
            ("double precision", "real"),
            ("double precision", "numeric(20,2)"),
            ("numeric", "numeric(12,2)"),
            ("numeric(10,2)", "numeric(10,4)"),
            ("numeric(10,4)", "numeric(12,2)"),
            ("numeric(10,0)", "integer"),
            ("numeric(16,2)", "double precision"),
            ("text", "character varying(255)"),
            ("character varying(20)", "character varying(10)"),
            ("character varying(20)", "character(10)"),
            ("integer", "character varying(10)"),
            ("text", "integer"),
            ("text", "uuid"),
            ("timestamp with time zone", "date"),
            ("timestamp without time zone", "timestamp(0) without time zone"),
            ("time with time zone", "time without time zone"),
            ("interval", "interval(0)"),
            ("bit varying", "bit varying(8)"),
            ("integer", "boolean"),
            ("bigint[]", "integer[]"),
            ("text", "text[]"),
        ] {
            assert!(!type_fits(old, new), "{old} -> {new}");
        }
    }
}
