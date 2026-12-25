//! `ops/*`: a schema that works now and costs later.

use std::collections::BTreeSet;

use pgmig_inspect::{ColumnLayout, Identities, Oid};
use pgmig_model::{Column, ConstraintKind, GeneratedKind, Model, Table};

use crate::{Rule, StatementContext, fits};

/// `ops/int-key-overflow`: a primary key or foreign key column is an `integer`, which runs out of
/// values at 2147483647. In a primary key of several columns only one that takes its values from a
/// sequence counts: the others number things within something else.
pub struct IntKeyOverflow;

impl Rule for IntKeyOverflow {
    fn name(&self) -> &str {
        "ops/int-key-overflow"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let known: BTreeSet<_> =
            int_keys(ctx.start, ctx.start_ids).into_iter().chain(int_keys(ctx.before, ctx.before_ids)).map(|k| k.id).collect();
        let mut reported = BTreeSet::new();
        int_keys(ctx.after, ctx.after_ids)
            .into_iter()
            .filter(|key| !known.contains(&key.id) && reported.insert(key.id.clone()))
            .map(|key| format!("{} is integer, which ends at 2147483647; use bigint", key.what))
            .collect()
    }
}

struct IntKey {
    /// The table, the column's number and the kind of key: the same whatever they are called.
    id: (Oid, String, &'static str),
    what: String,
}

fn int_keys(model: &Model, ids: &Identities) -> Vec<IntKey> {
    let mut out = Vec::new();
    for (name, table) in &model.tables {
        let Some(oid) = ids.relation(name) else { continue };
        let columns = model.table_columns(name).unwrap_or_default();
        for (column, kind) in key_columns(model, table, &columns) {
            if fits::column_base_type(model, column) != "integer" {
                continue;
            }
            let Some(id) = ids.column(oid, &column.name) else { continue };
            out.push(IntKey { id: (oid.clone(), id.number.clone(), kind), what: format!("{kind} column {name}.{}", column.name) });
        }
    }
    out
}

/// The columns of a table's own keys that have to hold as many values as a table has rows.
fn key_columns<'a>(model: &Model, table: &Table, columns: &'a [Column]) -> Vec<(&'a Column, &'static str)> {
    let column = |name: &String| columns.iter().find(|c| c.name == *name);
    let mut out = Vec::new();
    for constraint in &table.constraints {
        if constraint.kind == ConstraintKind::PrimaryKey {
            let numbered = |c: &Column| c.identity.is_some() || !c.default_sequences.is_empty();
            let keys = constraint.columns.iter().filter_map(column).filter(|c| constraint.columns.len() == 1 || numbered(c));
            out.extend(keys.map(|c| (c, "primary key")));
        }
        if let Some(references) = &constraint.references {
            let referenced = model.table_columns(&references.table).unwrap_or_default();
            // An integer holds every value of a smaller key.
            let is_large = |name: &String| {
                referenced.iter().any(|c| c.name == *name && matches!(fits::column_base_type(model, c), "integer" | "bigint"))
            };
            let keys = constraint.columns.iter().zip(&references.columns).filter(|(_, to)| is_large(to));
            out.extend(keys.filter_map(|(from, _)| column(from)).map(|c| (c, "foreign key")));
        }
    }
    out
}

/// `ops/column-alignment`: a table the statement makes takes less space with its columns in
/// another order: each value starts at a multiple of its type's alignment, and the gap before it is
/// lost in every row.
pub struct ColumnAlignment;

impl Rule for ColumnAlignment {
    fn name(&self) -> &str {
        "ops/column-alignment"
    }

    fn check(&self, ctx: &StatementContext<'_>) -> Vec<String> {
        let mut out = Vec::new();
        // A partition's columns are in its parent's order.
        for (name, table) in ctx.after.tables.iter().filter(|(_, t)| t.partition_of.is_none()) {
            let Some(oid) = ctx.after_ids.relation(name).filter(|oid| ctx.before_ids.relation_name(oid).is_none()) else { continue };
            let columns: Vec<(&str, ColumnLayout)> = table
                .columns
                .iter()
                .filter(|c| c.generated.as_ref().is_none_or(|g| g.kind != GeneratedKind::Virtual))
                .filter_map(|c| Some((c.name.as_str(), ctx.after_ids.column(oid, &c.name)?.layout)))
                .collect();
            let mut best = columns.clone();
            best.sort_by_key(|(_, layout)| packing_order(*layout));
            let saved = row_size(&columns).saturating_sub(row_size(&best));
            if saved > 0 {
                let order: Vec<&str> = best.iter().map(|(name, _)| *name).collect();
                out.push(format!(
                    "table {name} loses {saved} bytes of every row to alignment padding; this column order does not: {}",
                    order.join(", ")
                ));
            }
        }
        out
    }
}

/// Where a column goes in a row without gaps: fixed lengths before variable ones, wider alignments
/// first, and in one alignment those that leave the next column aligned first.
fn packing_order(layout: ColumnLayout) -> (bool, std::cmp::Reverse<u32>, bool) {
    let align = std::cmp::Reverse(layout.align);
    match layout.length {
        Some(length) => (false, align, !length.is_multiple_of(layout.align)),
        // Short values are stored without alignment, so the order among these is no matter.
        None => (true, std::cmp::Reverse(0), false),
    }
}

/// The bytes the fixed-length columns of a row take, with the gaps between them. Where a value of
/// variable length ends is not known, so what follows one is taken to need no gap.
fn row_size(columns: &[(&str, ColumnLayout)]) -> u32 {
    /// Rows start at a multiple of this (`MAXALIGN`).
    const ROW_ALIGN: u32 = 8;
    let (mut done, mut offset) = (0, 0u32);
    for (_, layout) in columns {
        match layout.length {
            Some(length) => offset = offset.next_multiple_of(layout.align) + length,
            None => {
                done += offset;
                offset = 0;
            }
        }
    }
    let size = done + offset;
    // A gap at the end of a row is there whatever the order, and takes the place of one inside it.
    if columns.iter().all(|(_, layout)| layout.length.is_some()) { size.next_multiple_of(ROW_ALIGN) } else { size }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(columns: &[(Option<u32>, u32)]) -> u32 {
        row_size(&columns.iter().map(|&(length, align)| ("c", ColumnLayout { length, align })).collect::<Vec<_>>())
    }

    #[test]
    fn row_sizes_count_the_gaps_that_are_certain() {
        const INT: (Option<u32>, u32) = (Some(4), 4);
        const BIG: (Option<u32>, u32) = (Some(8), 8);
        const TEXT: (Option<u32>, u32) = (None, 4);
        // The gap inside and the one at the end are the same four bytes.
        assert_eq!((size(&[INT, BIG]), size(&[BIG, INT])), (16, 16));
        assert_eq!((size(&[INT, BIG, INT]), size(&[BIG, INT, INT])), (24, 16));
        // No row ends at a known offset with text in it.
        assert_eq!((size(&[INT, BIG, TEXT]), size(&[BIG, INT, TEXT])), (16, 12));
        assert_eq!(size(&[INT, TEXT, BIG]), 12);
        assert_eq!(size(&[]), 0);
    }
}
