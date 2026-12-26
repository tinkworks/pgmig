//! Changes to generated columns (see the crate doc, "Table and column attributes").

use pgmig_model::{Column, GeneratedKind, QualName, quote_ident};

use crate::Change;

/// The change that makes `old`, a column of `table` with the columns `old_table`, generated as `new`
/// is in `new_table`; `None` when it already is. `ancestors` are those of a partition's own column.
pub(crate) fn change(
    table: &QualName,
    (old, old_table): (&Column, &[Column]),
    (new, new_table): (&Column, &[Column]),
    ancestors: &[QualName],
) -> Option<Change> {
    if old.generated == new.generated {
        return None;
    }
    let (table, column) = (table.clone(), new.name.clone());
    Some(match (&old.generated, &new.generated) {
        (Some(from), None) if from.kind == GeneratedKind::Stored => Change::DropExpression {
            table,
            column,
            columns: columns_used(&from.expression, old_table),
            functions: old.default_functions.clone(),
        },
        (Some(from), Some(to)) if from.kind == to.kind => {
            let (old_columns, columns) = (columns_used(&from.expression, old_table), columns_used(&to.expression, new_table));
            // Postgres refuses to change the type of a column an expression uses, and converts a
            // generated column's own only by an assignment cast of the old expression.
            let kept = columns.iter().filter(|c| old_columns.contains(c));
            if std::iter::once(&new.name).chain(kept).any(|c| retyped(c, old_table, new_table)) {
                return Some(Change::UnsupportedGeneratedChange { table, column, from: Some(from.clone()), to: Some(to.clone()) });
            }
            Change::SetExpression {
                table,
                column,
                from: from.clone(),
                to: to.clone(),
                old_columns,
                columns,
                old_functions: old.default_functions.clone(),
                functions: new.default_functions.clone(),
                ancestors: ancestors.to_vec(),
            }
        }
        (from, to) => Change::UnsupportedGeneratedChange { table, column, from: from.clone(), to: to.clone() },
    })
}

/// Whether `column` has another type or collation in `new` than in `old`.
fn retyped(column: &str, old: &[Column], new: &[Column]) -> bool {
    let find = |columns: &[Column]| columns.iter().find(|c| c.name == column).map(|c| (c.type_name.clone(), c.collation.clone()));
    find(old) != find(new)
}

/// The columns of `table` that `expression` names, as the server prints them. Conservative: a name
/// that is also in a string or is a function's counts too, which only orders the change after or
/// before one it does not need.
fn columns_used(expression: &str, table: &[Column]) -> Vec<String> {
    table.iter().filter(|c| expression_names(expression, &c.name)).map(|c| c.name.clone()).collect()
}

/// Whether a generated column's `expression`, as the server prints it, names `column`. Conservative: true
/// too when the name is only in a string or is a function's.
pub fn expression_names(expression: &str, column: &str) -> bool {
    names(expression, &quote_ident(column))
}

fn names(expression: &str, printed: &str) -> bool {
    let part_of_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || c == '"';
    expression
        .match_indices(printed)
        .any(|(i, _)| !expression[..i].ends_with(part_of_name) && !expression[i + printed.len()..].starts_with(part_of_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_is_named_as_a_whole_word_or_quoted() {
        assert!(names("(a * 2)", "a"));
        assert!(names("lower(a)", "a"));
        assert!(!names("(ab * a_b)", "a"));
        assert!(!names("(\"a b\" * 2)", "a"));
        assert!(names("(\"a b\" * 2)", "\"a b\""));
        assert!(!names("(\"é a\" * été)", "t"));
    }

    fn column(name: &str, type_name: &str, generated: Option<(&str, GeneratedKind)>) -> Column {
        Column {
            generated: generated.map(|(e, kind)| pgmig_model::GeneratedColumn { expression: e.into(), kind }),
            ..crate::tests::col(name, type_name)
        }
    }

    /// The change of `b`, the last column of both tables.
    fn change_of(old: &[Column], new: &[Column]) -> Option<Change> {
        let last = |t: &[Column]| t.last().expect("a column").clone();
        change(&QualName::new("public", "t"), (&last(old), old), (&last(new), new), &[])
    }

    #[test]
    fn only_what_postgres_does_in_place_is_planned() {
        use GeneratedKind::{Stored, Virtual};
        let a = || column("a", "integer", None);
        let b = |ty: &str, g: Option<(&str, GeneratedKind)>| column("b", ty, g);
        let of = |old: Column, new: Column| change_of(&[a(), old], &[a(), new]);
        let stored = || b("integer", Some(("(a * 2)", Stored)));
        assert_eq!(of(stored(), stored()), None);
        assert!(matches!(of(stored(), b("integer", None)), Some(Change::DropExpression { columns, .. }) if columns == ["a"]));
        // The values are kept, so they can be converted.
        assert!(matches!(of(stored(), b("text", None)), Some(Change::DropExpression { .. })));
        assert!(matches!(of(stored(), b("integer", Some(("(a * 3)", Stored)))), Some(Change::SetExpression { .. })));
        for (old, new) in [
            (b("integer", None), stored()),
            (stored(), b("integer", Some(("(a * 2)", Virtual)))),
            (b("integer", Some(("(a * 2)", Virtual))), b("integer", None)),
            (stored(), b("bigint", Some(("(a * 3)", Stored)))),
        ] {
            let got = of(old, new);
            assert!(matches!(got, Some(Change::UnsupportedGeneratedChange { .. })), "{got:?}");
        }
    }

    #[test]
    fn a_column_both_expressions_use_cannot_change_type() {
        let table = |a: &str, c: &str, e: &str| {
            [column("a", a, None), column("c", c, None), column("b", "integer", Some((e, GeneratedKind::Stored)))]
        };
        let both = change_of(&table("integer", "integer", "(a * 2)"), &table("bigint", "integer", "(a * 3)"));
        assert!(matches!(both, Some(Change::UnsupportedGeneratedChange { .. })), "{both:?}");
        let one_each = change_of(&table("integer", "integer", "(a * 2)"), &table("bigint", "bigint", "(c * 3)"));
        assert!(matches!(one_each, Some(Change::SetExpression { .. })), "{one_each:?}");
    }
}
