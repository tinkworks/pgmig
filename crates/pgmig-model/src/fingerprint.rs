//! The schema fingerprint: a hash of a [`Model`] that is the same for the same schema wherever it
//! was read from (a live database or a shadow replay; pgmem or any supported Postgres version).
//!
//! The hash is SHA-256 of the canonical text ([`canonical`]), printed as `h1:<base64>`. The
//! canonical text is written by hand rather than derived from the serde representation, so a field
//! added to the model changes the fingerprint only when this module is changed to include it, and
//! then [`FORMAT`] changes too.
//!
//! # What enters
//!
//! Exactly what the diff compares, so two models have the same fingerprint when (and, up to hash
//! collisions, only when) the diff finds nothing to change between them:
//!
//! - extensions: name, schema through [`extension_schema_key`] (not the version: see
//!   [`Extension::version`]);
//! - schemas: name, comment;
//! - enums: name, labels in order, comment;
//! - domains: name, base type, collation, default, `NOT NULL`, comment; check constraints by name,
//!   each with its definition (without `NOT VALID`), whether it is validated, and comment;
//! - composite types: name, comment; attributes by name (as columns), each with its type,
//!   collation and comment;
//! - sequences: name, data type, options, `OWNED BY`, comment;
//! - tables: name, comment; columns by name (column order is not compared: Postgres cannot reorder
//!   columns, so a diff never tries to), each with its type, `NOT NULL`, default, comment,
//!   identity (how it is generated and its sequence options), collation, generated expression,
//!   storage and compression; constraints by name, each with its kind, definition and comment;
//!   indexes by name, each with its definition and comment; a partitioned table's partition key,
//!   a partition's parent and bound, whether the table is `UNLOGGED`, its storage parameters and
//!   its replica identity; triggers by name, each with its definition, enabled state and comment;
//!   views: name, definition, options and comment; materialized views:
//!   name, definition, storage options and comment, and their indexes by name with definition
//!   and comment; functions and procedures: name and input argument types (via the map's key),
//!   arguments (mode, name and type), result, language, volatility, strictness, security definer,
//!   leakproof, parallel safety, cost, rows, `SET` options, body (and whether it is a SQL-standard
//!   body) and comment.
//!
//! Left out, because they are derived from what enters or are named by the server rather than by
//! the schema: [`Column::type_ref`], [`Column::default_sequences`] and
//! [`Column::default_functions`] (read from the type and the default), [`Identity::sequence`] (whatever name Postgres picked), [`ColumnStorage::type_default`]
//! (read from the column's type), and a constraint's flags,
//! columns and references (which say nothing its definition doesn't; the referenced index name
//! is the catalog's), and an index's uniqueness and columns (its definition says them) and whether its
//! table is partitioned (the table says that), and a partition's copies of its parent's indexes and
//! keys ([`Table::inherited`], named by the server), views' and materialized views' columns and
//! catalog dependencies (derived from their definitions), a materialized view's populated
//! state (data state, read only to choose `WITH [NO] DATA` when created), and routines'
//! argument and result type references and catalog dependencies (derived from their types), and
//! views' and materialized views' routine dependencies (derived from their definitions), and
//! triggers' function and catalog dependencies (derived from their definitions and catalog).
//!
//! Indexes, domains, composite types and partitioning entered the fingerprint without a new [`FORMAT`]: a model
//! without them writes no record of them, so its fingerprint is what it was. A schema with them
//! fingerprints differently from before, as it should: earlier versions did not read them at all.
//!
//! # Encoding
//!
//! One record per line, in model order (maps are sorted by identity; columns, constraints and
//! indexes are sorted by name). A record is a tag and fields in a fixed order, separated by spaces. A string
//! is `<byte length>:<bytes>`, so any text, including spaces and newlines, is unambiguous; an
//! absent value is `-`, and a present optional value is `+` and then its fields. Integers are decimal and
//! booleans are `t` or `f`. A list is its length, then its items.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha2::{Digest, Sha256};

use crate::{
    ArgMode, Attribute, CheckOption, Column, ColumnCompression, ColumnStorage, Composite, Constraint, ConstraintKind, Domain,
    DomainConstraint, Enum, Extension, Generated, GeneratedColumn, GeneratedKind, Identity, Index, MaterializedView, Model, OwnedBy,
    ParallelSafety, PartitionOf, QualName, ReplicaIdentity, Routine, RoutineArg, RoutineId, Schema, Sequence, SequenceOptions, StorageMode,
    Table, Trigger, TriggerEnabled, View, ViewOptions, Volatility,
};

/// The first line of the canonical text. Changing what enters the fingerprint, or how it is
/// written, changes this, so fingerprints of different formats never compare equal by accident.
pub const FORMAT: &str = "pgmig-fingerprint-v1";

/// The fingerprint of `model`: `h1:` and the base64 SHA-256 of [`canonical`].
pub fn fingerprint(model: &Model) -> String {
    format!("h1:{}", BASE64.encode(Sha256::digest(canonical(model).as_bytes())))
}

/// The text [`fingerprint`] hashes (see the module documentation).
///
/// Every struct is destructured with all its fields named (no `..`), so a field added to the model
/// does not compile here until it is either written or listed as excluded with the reason.
pub fn canonical(model: &Model) -> String {
    let Model { schemas, tables, enums, sequences, domains, composites, extensions, views, materialized_views, functions, procedures } =
        model;
    let mut w = Writer(format!("{FORMAT}\n"));
    // Only written when there are extensions, so a model without them keeps its fingerprint.
    for e in extensions.values() {
        // The version is recorded in the model but says nothing about the scheme (see
        // `Extension::version`), so two models differing only in it fingerprint alike — as the
        // diff, which ignores it too, finds nothing to change. The schema enters through
        // `extension_schema_key`, as the diff compares it: `public` and `pg_catalog` (the two
        // backend-default namespaces) fingerprint alike, any other schema as itself.
        let Extension { name, schema, version: _ } = e;
        w.tag("extension").str(name).str(crate::extension_schema_key(schema)).end();
    }
    for s in schemas.values() {
        let Schema { name, comment } = s;
        w.tag("schema").str(name).opt(comment).end();
    }
    for e in enums.values() {
        let Enum { name, labels, comment } = e;
        w.tag("enum").name(name).list(labels).opt(comment).end();
    }
    for d in domains.values() {
        let Domain {
            name,
            base_type,
            // Derived from the base type.
            base_ref: _,
            collation,
            default,
            not_null,
            constraints,
            comment,
        } = d;
        w.tag("domain").name(name).str(base_type).opt_name(collation).opt(default).bool(*not_null).opt(comment).end();
        let mut constraints: Vec<_> = constraints.iter().collect();
        constraints.sort_by(|a, b| a.name.cmp(&b.name));
        for c in constraints {
            // `validated` says whether the body ends in `NOT VALID`.
            let DomainConstraint { name, definition: _, validated, comment } = c;
            w.tag("domain_constraint").str(name).str(c.body()).bool(*validated).opt(comment).end();
        }
    }
    for c in composites.values() {
        let Composite { name, attributes, comment } = c;
        w.tag("composite").name(name).opt(comment).end();
        let mut attributes: Vec<_> = attributes.iter().collect();
        attributes.sort_by(|a, b| a.name.cmp(&b.name));
        for a in attributes {
            let Attribute {
                name,
                type_name,
                // Derived from the type name.
                type_ref: _,
                collation,
                comment,
            } = a;
            w.tag("attribute").str(name).str(type_name).opt_name(collation).opt(comment).end();
        }
    }
    for s in sequences.values() {
        let Sequence { name, data_type, options, owned_by, comment } = s;
        w.tag("sequence").name(name).str(data_type).options(options);
        match owned_by {
            Some(OwnedBy { table, column }) => w.raw("+").name(table).str(column),
            None => w.raw("-"),
        };
        w.opt(comment).end();
    }
    for t in tables.values() {
        // A partition's copies of its parent's indexes and keys are named by the server, and the
        // diff does not compare them.
        let Table {
            name,
            columns,
            comment,
            constraints,
            indexes,
            partition_key,
            partition_of,
            inherited: _,
            unlogged,
            reloptions,
            replica_identity,
            triggers,
        } = t;
        w.tag("table").name(name).opt(comment).end();
        // Written only for partitioned tables and partitions, so other tables keep their records.
        if let Some(key) = partition_key {
            w.tag("partition_key").str(key).end();
        }
        if let Some(PartitionOf { parent, bound }) = partition_of {
            w.tag("partition_of").name(parent).str(bound).end();
        }
        if *unlogged {
            w.tag("unlogged").end();
        }
        if !reloptions.is_empty() {
            w.tag("table_options").list(reloptions).end();
        }
        match replica_identity {
            ReplicaIdentity::Default => {}
            ReplicaIdentity::Nothing => w.tag("replica_identity").raw("nothing").end(),
            ReplicaIdentity::Full => w.tag("replica_identity").raw("full").end(),
            ReplicaIdentity::Index(index) => w.tag("replica_identity").raw("index").str(index).end(),
        }
        let mut columns: Vec<_> = columns.iter().collect();
        columns.sort_by(|a, b| a.name.cmp(&b.name));
        for c in columns {
            let Column {
                name,
                type_name,
                // Derived from the type name.
                type_ref: _,
                not_null,
                default,
                comment,
                // Derived from the default expression.
                default_sequences: _,
                default_functions: _,
                identity,
                collation,
                generated: generated_column,
                storage,
                compression,
            } = c;
            w.tag("column").str(name).str(type_name).bool(*not_null).opt(default).opt(comment);
            match identity {
                Some(Identity {
                    generated: how,
                    options,
                    // Whatever name Postgres picked.
                    sequence: _,
                }) => w.raw("+").raw(generated(*how)).options(options),
                None => w.raw("-"),
            };
            // Written only when present, so a column without them keeps its record.
            if collation.is_some() || generated_column.is_some() || storage.is_some() || compression.is_some() {
                w.opt_name(collation);
                match generated_column {
                    Some(GeneratedColumn { expression, kind }) => w.raw("+").str(expression).raw(match kind {
                        GeneratedKind::Stored => "stored",
                        GeneratedKind::Virtual => "virtual",
                    }),
                    None => w.raw("-"),
                };
                match storage {
                    // The type default is derived from `type_name`.
                    Some(ColumnStorage { mode, type_default: _ }) => w.raw("+").raw(storage_name(*mode)),
                    None => w.raw("-"),
                };
                match compression {
                    Some(ColumnCompression::Pglz) => w.raw("+pglz"),
                    Some(ColumnCompression::Lz4) => w.raw("+lz4"),
                    None => w.raw("-"),
                };
            }
            w.end();
        }
        let mut constraints: Vec<_> = constraints.iter().collect();
        constraints.sort_by(|a, b| a.name.cmp(&b.name));
        for c in constraints {
            let Constraint {
                name,
                kind: k,
                definition,
                // The definition already says these (deferrability, validity, columns, target).
                deferrable: _,
                deferred: _,
                validated: _,
                columns: _,
                references: _,
                comment,
                // The definition already says what the index is; the table says it is partitioned.
                index_definition: _,
                on_partitioned_table: _,
            } = c;
            w.tag("constraint").str(name).raw(kind(*k)).str(definition).opt(comment).end();
        }
        let mut indexes: Vec<_> = indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            let Index {
                name,
                definition,
                // The definition already says these.
                unique: _,
                columns: _,
                // Read from the table, which a diff never changes.
                on_partitioned_table: _,
                comment,
            } = i;
            w.tag("index").str(name).str(definition).opt(comment).end();
        }
        // Written only when present, so a table without triggers keeps its records.
        if !triggers.is_empty() {
            let mut triggers: Vec<_> = triggers.iter().collect();
            triggers.sort_by(|a, b| a.name.cmp(&b.name));
            for trigger in triggers {
                let Trigger {
                    name,
                    definition,
                    enabled,
                    // Derived from the definition.
                    function: _,
                    comment,
                    // Read from pg_depend; the definition says what it uses.
                    dependencies: _,
                } = trigger;
                w.tag("trigger").str(name).str(definition).raw(trigger_enabled(*enabled)).opt(comment).end();
            }
        }
    }
    for v in views.values() {
        let View {
            name,
            definition,
            // Derived from the definition.
            columns: _,
            comment,
            options,
            // Read from pg_depend; the definition says what the view uses.
            dependencies: _,
            routine_dependencies: _,
        } = v;
        let ViewOptions { security_barrier, security_invoker, check_option } = options;
        w.tag("view").name(name).str(definition).opt(comment).bool(*security_barrier).bool(*security_invoker);
        match check_option {
            Some(CheckOption::Local) => w.raw("local"),
            Some(CheckOption::Cascaded) => w.raw("cascaded"),
            None => w.raw("-"),
        };
        w.end();
    }
    for m in materialized_views.values() {
        let MaterializedView {
            name,
            definition,
            // Derived from the definition.
            columns: _,
            comment,
            // Data state: only selects WITH [NO] DATA when created, and the diff does not
            // compare existing views by it.
            populated: _,
            reloptions,
            indexes,
            // Read from pg_depend; the definition says what the view uses.
            dependencies: _,
            routine_dependencies: _,
        } = m;
        w.tag("materialized_view").name(name).str(definition).opt(comment).end();
        if !reloptions.is_empty() {
            w.tag("materialized_view_options").list(reloptions).end();
        }
        let mut indexes: Vec<_> = indexes.iter().collect();
        indexes.sort_by(|a, b| a.name.cmp(&b.name));
        for i in indexes {
            let Index {
                name,
                definition,
                // The definition already says these.
                unique: _,
                columns: _,
                // A materialized view is not partitioned.
                on_partitioned_table: _,
                comment,
            } = i;
            w.tag("materialized_view_index").str(name).str(definition).opt(comment).end();
        }
    }
    write_routines(&mut w, "function", functions);
    write_routines(&mut w, "procedure", procedures);
    w.0
}

fn write_routines(w: &mut Writer, tag: &str, routines: &std::collections::BTreeMap<RoutineId, Routine>) {
    for r in routines.values() {
        let Routine {
            name,
            args,
            result,
            // Derived from the result type.
            result_ref: _,
            language,
            volatility,
            strict,
            security_definer,
            leakproof,
            parallel_safety,
            cost,
            rows,
            config,
            body,
            sql_body,
            comment,
            // Read from the signature types and pg_depend; the signature says what they are.
            dependencies: _,
        } = r;
        w.tag(tag).name(name).str(language).raw(volatility_name(*volatility)).bool(*strict).bool(*security_definer);
        w.bool(*leakproof).raw(parallel_name(*parallel_safety)).str(cost).str(rows);
        match result {
            Some(result) => w.raw("+").str(result),
            None => w.raw("-"),
        };
        w.int(args.len() as i64);
        for a in args {
            let RoutineArg { mode, name, type_name, type_ref: _ } = a;
            w.raw(arg_mode_name(*mode)).opt(name).str(type_name);
        }
        w.list(config).str(body).bool(*sql_body).opt(comment).end();
    }
}

fn volatility_name(v: Volatility) -> &'static str {
    match v {
        Volatility::Immutable => "immutable",
        Volatility::Stable => "stable",
        Volatility::Volatile => "volatile",
    }
}

fn parallel_name(p: ParallelSafety) -> &'static str {
    match p {
        ParallelSafety::Safe => "safe",
        ParallelSafety::Restricted => "restricted",
        ParallelSafety::Unsafe => "unsafe",
    }
}

fn arg_mode_name(m: ArgMode) -> &'static str {
    match m {
        ArgMode::In => "in",
        ArgMode::Out => "out",
        ArgMode::InOut => "in_out",
        ArgMode::Variadic => "variadic",
    }
}

fn generated(g: Generated) -> &'static str {
    match g {
        Generated::Always => "always",
        Generated::ByDefault => "by_default",
    }
}

fn storage_name(mode: StorageMode) -> &'static str {
    match mode {
        StorageMode::Plain => "plain",
        StorageMode::External => "external",
        StorageMode::Extended => "extended",
        StorageMode::Main => "main",
    }
}

fn trigger_enabled(e: TriggerEnabled) -> &'static str {
    match e {
        TriggerEnabled::Origin => "origin",
        TriggerEnabled::Disabled => "disabled",
        TriggerEnabled::Replica => "replica",
        TriggerEnabled::Always => "always",
    }
}

fn kind(k: ConstraintKind) -> &'static str {
    match k {
        ConstraintKind::PrimaryKey => "primary_key",
        ConstraintKind::Unique => "unique",
        ConstraintKind::Check => "check",
        ConstraintKind::ForeignKey => "foreign_key",
        ConstraintKind::Exclusion => "exclusion",
    }
}

/// Builds the canonical text: each field is written after a space, each record ends with `\n`.
struct Writer(String);

impl Writer {
    fn tag(&mut self, tag: &str) -> &mut Writer {
        self.0.push_str(tag);
        self
    }

    fn raw(&mut self, token: &str) -> &mut Writer {
        self.0.push(' ');
        self.0.push_str(token);
        self
    }

    fn str(&mut self, s: &str) -> &mut Writer {
        let _ = write!(self.0, " {}:{s}", s.len());
        self
    }

    fn opt(&mut self, s: &Option<String>) -> &mut Writer {
        match s {
            Some(s) => self.raw("+").str(s),
            None => self.raw("-"),
        }
    }

    fn opt_name(&mut self, n: &Option<QualName>) -> &mut Writer {
        match n {
            Some(n) => self.raw("+").name(n),
            None => self.raw("-"),
        }
    }

    fn int(&mut self, n: i64) -> &mut Writer {
        let _ = write!(self.0, " {n}");
        self
    }

    fn bool(&mut self, b: bool) -> &mut Writer {
        self.raw(if b { "t" } else { "f" })
    }

    fn name(&mut self, n: &QualName) -> &mut Writer {
        let QualName { schema, name } = n;
        self.str(schema).str(name)
    }

    fn list(&mut self, items: &[String]) -> &mut Writer {
        let _ = write!(self.0, " {}", items.len());
        for s in items {
            self.str(s);
        }
        self
    }

    fn options(&mut self, o: &SequenceOptions) -> &mut Writer {
        let SequenceOptions { start, increment, min, max, cache, cycle } = *o;
        self.int(start).int(increment).int(min).int(max).int(cache).bool(cycle)
    }

    fn end(&mut self) {
        self.0.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ArgMode, Dependency, Index, ParallelSafety, References, RoutineArg, RoutineId, ViewColumn, Volatility};

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: type_name.into(),
            type_ref: None,
            not_null: false,
            default: None,
            comment: None,
            default_sequences: vec![],
            default_functions: Vec::new(),
            identity: None,

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        }
    }

    fn t() -> QualName {
        QualName::new("app", "users")
    }

    /// One of everything the fingerprint reads.
    fn sample() -> Model {
        let ints = SequenceOptions::defaults("integer", 1).expect("integer");
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), Schema { name: "app".into(), comment: Some("the app".into()) });
        let columns = vec![
            Column {
                identity: Some(Identity {
                    generated: Generated::ByDefault,
                    options: ints,
                    sequence: Some(QualName::new("app", "users_id_seq")),
                }),
                not_null: true,
                ..column("id", "integer")
            },
            Column {
                default: Some("nextval('app.users_n_seq'::regclass)".into()),
                default_sequences: vec![QualName::new("app", "users_n_seq")],
                default_functions: Vec::new(),
                ..column("n", "integer")
            },
            Column { type_ref: Some(QualName::new("app", "mood")), comment: Some("how they feel".into()), ..column("mood", "app.mood") },
            column("team", "integer"),
        ];
        let pk = Constraint {
            name: "users_pkey".into(),
            kind: ConstraintKind::PrimaryKey,
            definition: "PRIMARY KEY (id)".into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["id".into()],
            references: None,
            comment: Some("the key".into()),
            index_definition: None,
            on_partitioned_table: false,
        };
        let fk = Constraint {
            name: "users_team_fkey".into(),
            kind: ConstraintKind::ForeignKey,
            definition: "FOREIGN KEY (team) REFERENCES app.users(id)".into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["team".into()],
            references: Some(References { table: t(), columns: vec!["id".into()], constraint: Some("users_pkey".into()) }),
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
        };
        let indexes = vec![
            Index {
                name: "users_team_idx".into(),
                definition: "CREATE INDEX users_team_idx ON app.users USING btree (team) WHERE (team > 0)".into(),
                unique: false,
                columns: vec!["team".into()],
                comment: Some("by team".into()),
                on_partitioned_table: false,
            },
            Index {
                name: "users_n_key".into(),
                definition: "CREATE UNIQUE INDEX users_n_key ON app.users USING btree (n)".into(),
                unique: true,
                columns: vec!["n".into()],
                comment: None,
                on_partitioned_table: false,
            },
        ];
        m.tables.insert(
            t(),
            Table {
                name: t(),
                columns,
                comment: Some("people".into()),
                constraints: vec![pk, fk],
                indexes,
                partition_key: None,
                partition_of: None,
                inherited: Default::default(),

                reloptions: Vec::new(),
                replica_identity: Default::default(),
                unlogged: false,
                triggers: Vec::new(),
            },
        );
        let mood = QualName::new("app", "mood");
        m.enums.insert(mood.clone(), Enum { name: mood, labels: vec!["sad".into(), "ok".into()], comment: None });
        let seq = QualName::new("app", "users_n_seq");
        m.sequences.insert(
            seq.clone(),
            Sequence {
                name: seq,
                data_type: "integer".into(),
                options: ints,
                owned_by: Some(OwnedBy { table: t(), column: "n".into() }),
                comment: None,
            },
        );
        m
    }

    /// A change made to a model, and what it changes.
    type Edit = fn(&mut Model);

    fn table(m: &mut Model) -> &mut Table {
        m.tables.get_mut(&t()).expect("table")
    }

    fn col<'a>(m: &'a mut Model, name: &str) -> &'a mut Column {
        table(m).columns.iter_mut().find(|c| c.name == name).expect("column")
    }

    #[test]
    fn canonical_text_is_pinned() {
        let want = "pgmig-fingerprint-v1
schema 3:app + 7:the app
schema 6:public + 22:standard public schema
enum 3:app 4:mood 2 3:sad 2:ok -
sequence 3:app 11:users_n_seq 7:integer 1 1 1 2147483647 1 f + 3:app 5:users 1:n -
table 3:app 5:users + 6:people
column 2:id 7:integer t - - + by_default 1 1 1 2147483647 1 f
column 4:mood 8:app.mood f - + 13:how they feel -
column 1:n 7:integer f + 36:nextval('app.users_n_seq'::regclass) - -
column 4:team 7:integer f - - -
constraint 10:users_pkey primary_key 16:PRIMARY KEY (id) + 7:the key
constraint 15:users_team_fkey foreign_key 43:FOREIGN KEY (team) REFERENCES app.users(id) -
index 11:users_n_key 60:CREATE UNIQUE INDEX users_n_key ON app.users USING btree (n) -
index 14:users_team_idx 76:CREATE INDEX users_team_idx ON app.users USING btree (team) WHERE (team > 0) + 7:by team
";
        assert_eq!(canonical(&sample()), want);
    }

    /// Indexes came without a new format: a model without them keeps the fingerprint it had.
    #[test]
    fn a_model_without_indexes_keeps_its_fingerprint() {
        let mut m = sample();
        table(&mut m).indexes.clear();
        assert!(!canonical(&m).contains("\nindex "));
        assert_eq!(fingerprint(&m), "h1:5sXCRUfyLpra3Bf30ZJnHjIRFWDat5XAQWp/AOGtM0M=");
    }

    #[test]
    fn fingerprint_is_h1_base64_sha256() {
        let fp = fingerprint(&Model::default());
        // SHA-256 of "pgmig-fingerprint-v1\n".
        let want = format!("h1:{}", BASE64.encode(Sha256::digest(b"pgmig-fingerprint-v1\n")));
        assert_eq!(fp, want);
        assert_eq!(fp.len(), 3 + 44);
    }

    #[test]
    fn column_and_constraint_order_are_ignored() {
        let base = fingerprint(&sample());
        let mut m = sample();
        table(&mut m).columns.reverse();
        table(&mut m).constraints.reverse();
        table(&mut m).indexes.reverse();
        assert_eq!(fingerprint(&m), base);
    }

    #[test]
    fn what_the_diff_ignores_is_ignored() {
        let base = fingerprint(&sample());
        let unchanged: Vec<(&str, Edit)> = vec![
            ("identity sequence name", |m| {
                col(m, "id").identity.as_mut().expect("identity").sequence = Some(QualName::new("app", "users_id_seq1"))
            }),
            ("identity sequence unknown", |m| col(m, "id").identity.as_mut().expect("identity").sequence = None),
            ("type_ref", |m| col(m, "mood").type_ref = None),
            ("default_sequences", |m| col(m, "n").default_sequences.clear()),
            ("constraint columns", |m| table(m).constraints[1].columns.clear()),
            ("index columns", |m| table(m).indexes[0].columns.clear()),
            ("index unique flag", |m| table(m).indexes[1].unique = false),
            ("constraint referenced index", |m| table(m).constraints[1].references.as_mut().expect("references").constraint = None),
            ("a partition's copies of its parent's indexes and keys", |m| {
                let t = table(m);
                t.inherited.indexes = t.indexes.clone();
                t.inherited.constraints = t.constraints.clone();
            }),
        ];
        for (what, change) in unchanged {
            let mut m = sample();
            change(&mut m);
            assert_eq!(fingerprint(&m), base, "{what}");
        }
    }

    #[test]
    fn every_compared_field_changes_the_fingerprint() {
        let changes: Vec<(&str, Edit)> = vec![
            ("schema added", |m| {
                m.schemas.insert("b".into(), Schema { name: "b".into(), comment: None });
            }),
            ("schema comment", |m| m.schemas.get_mut("app").expect("app").comment = None),
            ("public comment", |m| m.schemas.get_mut("public").expect("public").comment = Some("standard public schema ".into())),
            ("enum label", |m| m.enums.values_mut().for_each(|e| e.labels[1] = "fine".into())),
            ("enum label order", |m| m.enums.values_mut().for_each(|e| e.labels.reverse())),
            ("enum label added", |m| m.enums.values_mut().for_each(|e| e.labels.push("happy".into()))),
            ("enum comment", |m| m.enums.values_mut().for_each(|e| e.comment = Some("x".into()))),
            ("sequence type", |m| m.sequences.values_mut().for_each(|s| s.data_type = "bigint".into())),
            ("sequence start", |m| m.sequences.values_mut().for_each(|s| s.options.start = 5)),
            ("sequence increment", |m| m.sequences.values_mut().for_each(|s| s.options.increment = 2)),
            ("sequence min", |m| m.sequences.values_mut().for_each(|s| s.options.min = 0)),
            ("sequence max", |m| m.sequences.values_mut().for_each(|s| s.options.max = 100)),
            ("sequence cache", |m| m.sequences.values_mut().for_each(|s| s.options.cache = 10)),
            ("sequence cycle", |m| m.sequences.values_mut().for_each(|s| s.options.cycle = true)),
            ("sequence owner", |m| m.sequences.values_mut().for_each(|s| s.owned_by = None)),
            ("sequence owner column", |m| {
                m.sequences.values_mut().for_each(|s| s.owned_by.as_mut().expect("owned").column = "team".into())
            }),
            ("sequence comment", |m| m.sequences.values_mut().for_each(|s| s.comment = Some("x".into()))),
            ("table comment", |m| table(m).comment = None),
            ("column dropped", |m| table(m).columns.retain(|c| c.name != "team")),
            ("column renamed", |m| col(m, "team").name = "squad".into()),
            ("column type", |m| col(m, "team").type_name = "bigint".into()),
            ("column not null", |m| col(m, "team").not_null = true),
            ("column default", |m| col(m, "team").default = Some("0".into())),
            ("column default text", |m| col(m, "n").default = Some("nextval('app.users_n_seq')".into())),
            ("column comment", |m| col(m, "team").comment = Some("".into())),
            ("identity added", |m| {
                col(m, "team").identity = col(m, "id").identity.clone();
            }),
            ("identity dropped", |m| col(m, "id").identity = None),
            ("identity generated", |m| col(m, "id").identity.as_mut().expect("identity").generated = Generated::Always),
            ("identity option", |m| col(m, "id").identity.as_mut().expect("identity").options.cache = 20),
            ("constraint renamed", |m| table(m).constraints[0].name = "pk".into()),
            ("constraint kind", |m| table(m).constraints[0].kind = ConstraintKind::Unique),
            ("constraint definition", |m| table(m).constraints[1].definition.push_str(" DEFERRABLE")),
            ("constraint comment", |m| table(m).constraints[1].comment = Some("x".into())),
            ("constraint dropped", |m| table(m).constraints.truncate(1)),
            ("index renamed", |m| table(m).indexes[0].name = "users_by_team".into()),
            ("index definition", |m| table(m).indexes[0].definition = "CREATE INDEX users_team_idx ON app.users USING hash (team)".into()),
            ("index comment", |m| table(m).indexes[1].comment = Some("x".into())),
            ("index dropped", |m| table(m).indexes.truncate(1)),
            ("partition key", |m| table(m).partition_key = Some("RANGE (id)".into())),
            ("partition key text", |m| table(m).partition_key = Some("LIST (id)".into())),
            ("partition of", |m| table(m).partition_of = Some(PartitionOf { parent: QualName::new("app", "p"), bound: "DEFAULT".into() })),
            ("partition bound", |m| {
                table(m).partition_of = Some(PartitionOf { parent: QualName::new("app", "p"), bound: "FOR VALUES IN (1)".into() })
            }),
            ("partition parent", |m| {
                table(m).partition_of = Some(PartitionOf { parent: QualName::new("app", "q"), bound: "DEFAULT".into() })
            }),
            ("table renamed", |m| {
                let mut tb = m.tables.remove(&t()).expect("table");
                tb.name = QualName::new("app", "people");
                m.tables.insert(tb.name.clone(), tb);
            }),
        ];
        let base = fingerprint(&sample());
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = sample();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
    }

    #[test]
    fn strings_cannot_run_into_each_other() {
        // Without length prefixes these two tables would print the same fields.
        let one = |comment: &str, schema: &str| {
            let mut m = Model::default();
            m.schemas.insert(schema.into(), Schema { name: schema.into(), comment: Some(comment.into()) });
            fingerprint(&m)
        };
        assert_ne!(one("a b", "c"), one("a", "b c"));
        assert_ne!(one("a\nschema 1:b -", "x"), one("a", "x"));
        let empty = |comment: Option<&str>| {
            let mut m = Model::default();
            m.schemas.insert("s".into(), Schema { name: "s".into(), comment: comment.map(Into::into) });
            fingerprint(&m)
        };
        assert_ne!(empty(None), empty(Some("")));
    }

    /// [`sample`] with a domain and a composite type.
    fn with_types() -> Model {
        let mut m = sample();
        let d = QualName::new("app", "posint");
        let check = |name: &str, definition: &str, validated| DomainConstraint {
            name: name.into(),
            definition: definition.into(),
            validated,
            comment: None,
        };
        m.domains.insert(
            d.clone(),
            Domain {
                name: d.clone(),
                base_type: "integer".into(),
                base_ref: None,
                collation: None,
                default: Some("1".into()),
                not_null: true,
                constraints: vec![
                    check("posint_small", "CHECK ((VALUE < 10)) NOT VALID", false),
                    check("posint_check", "CHECK ((VALUE > 0))", true),
                ],
                comment: Some("pos".into()),
            },
        );
        let p = QualName::new("app", "pair");
        let attr = |name: &str, type_name: &str, type_ref: Option<QualName>| Attribute {
            name: name.into(),
            type_name: type_name.into(),
            type_ref,
            collation: None,
            comment: None,
        };
        m.composites.insert(
            p.clone(),
            Composite { name: p, attributes: vec![attr("b", "app.posint", Some(d)), attr("a", "text", None)], comment: None },
        );
        m
    }

    fn domain(m: &mut Model) -> &mut Domain {
        m.domains.values_mut().next().expect("domain")
    }

    fn composite(m: &mut Model) -> &mut Composite {
        m.composites.values_mut().next().expect("composite")
    }

    #[test]
    fn extensions_enter_the_canonical_text_only_when_present() {
        let ext = |name: &str, schema: &str, version: &str| Extension { name: name.into(), schema: schema.into(), version: version.into() };
        let mut m = Model::default();
        assert!(!canonical(&m).contains("extension"), "a model without extensions keeps its fingerprint");
        m.extensions.insert("citext".into(), ext("citext", "public", "1.8"));
        let base = fingerprint(&m);
        // `public` enters through its canonical key, `pg_catalog` (see `extension_schema_key`).
        assert!(canonical(&m).contains("extension 6:citext 10:pg_catalog\n"), "{}", canonical(&m));
        // The version is not compared (see `Extension::version`): a version-only change keeps
        // the fingerprint, as it leaves the diff empty.
        let mut reversioned = m.clone();
        reversioned.extensions.insert("citext".into(), ext("citext", "public", "1.7"));
        assert_eq!(fingerprint(&reversioned), base, "extension version");
        // The two backend-default namespaces compare equal, as in the diff.
        let mut catalog = m.clone();
        catalog.extensions.insert("citext".into(), ext("citext", "pg_catalog", "1.8"));
        assert_eq!(fingerprint(&catalog), base, "extension schema public vs pg_catalog");
        for (what, change) in [("extension added", ext("pgcrypto", "public", "1.4")), ("extension schema", ext("citext", "ext", "1.8"))] {
            let mut other = m.clone();
            other.extensions.insert(change.name.clone(), change);
            assert_ne!(fingerprint(&other), base, "{what}");
        }
        let mut gone = m.clone();
        gone.extensions.clear();
        assert_ne!(fingerprint(&gone), base, "extension dropped");
    }

    #[test]
    fn domains_and_composite_types_enter_the_canonical_text() {
        let text = canonical(&with_types());
        assert!(
            text.contains(
                "enum 3:app 4:mood 2 3:sad 2:ok -
domain 3:app 6:posint 7:integer - + 1:1 t + 3:pos
domain_constraint 12:posint_check 19:CHECK ((VALUE > 0)) t -
domain_constraint 12:posint_small 20:CHECK ((VALUE < 10)) f -
composite 3:app 4:pair -
attribute 1:a 4:text - -
attribute 1:b 10:app.posint - -
sequence "
            ),
            "{text}"
        );
    }

    #[test]
    fn domain_and_composite_fields_the_diff_compares_change_the_fingerprint() {
        let base = fingerprint(&with_types());
        let unchanged: Vec<(&str, Edit)> = vec![
            ("base_ref", |m| domain(m).base_ref = Some(QualName::new("x", "y"))),
            ("attribute type_ref", |m| composite(m).attributes[0].type_ref = None),
            ("attribute order", |m| composite(m).attributes.reverse()),
            ("constraint order", |m| domain(m).constraints.reverse()),
            // pgmem prints no NOT VALID; the flag says it.
            ("NOT VALID in the definition", |m| domain(m).constraints[0].definition = "CHECK ((VALUE < 10))".into()),
        ];
        for (what, change) in unchanged {
            let mut m = with_types();
            change(&mut m);
            assert_eq!(fingerprint(&m), base, "{what}");
        }
        let changes: Vec<(&str, Edit)> = vec![
            ("domain base type", |m| domain(m).base_type = "bigint".into()),
            ("domain collation", |m| domain(m).collation = Some(QualName::new("pg_catalog", "C"))),
            ("domain default", |m| domain(m).default = None),
            ("domain not null", |m| domain(m).not_null = false),
            ("domain comment", |m| domain(m).comment = None),
            ("domain check", |m| domain(m).constraints[1].definition = "CHECK ((VALUE > 1))".into()),
            ("domain check validated", |m| domain(m).constraints[0].validated = true),
            ("domain check comment", |m| domain(m).constraints[0].comment = Some("c".into())),
            ("domain check dropped", |m| domain(m).constraints.truncate(1)),
            ("composite comment", |m| composite(m).comment = Some("c".into())),
            ("attribute type", |m| composite(m).attributes[1].type_name = "varchar".into()),
            ("attribute collation", |m| composite(m).attributes[1].collation = Some(QualName::new("pg_catalog", "C"))),
            ("attribute comment", |m| composite(m).attributes[1].comment = Some("c".into())),
            ("attribute dropped", |m| composite(m).attributes.truncate(1)),
            ("composite dropped", |m| m.composites.clear()),
            ("domain dropped", |m| m.domains.clear()),
        ];
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = with_types();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
    }
    #[test]
    fn table_and_column_attributes_enter_the_fingerprint() {
        let base = fingerprint(&sample());
        let changes: Vec<(&str, Edit)> = vec![
            ("unlogged", |m| table(m).unlogged = true),
            ("reloptions", |m| table(m).reloptions = vec!["fillfactor=70".into()]),
            ("replica identity full", |m| table(m).replica_identity = ReplicaIdentity::Full),
            ("replica identity nothing", |m| table(m).replica_identity = ReplicaIdentity::Nothing),
            ("replica identity index", |m| table(m).replica_identity = ReplicaIdentity::Index("users_team_idx".into())),
            ("column collation", |m| col(m, "team").collation = Some(QualName::new("pg_catalog", "C"))),
            ("column generated", |m| {
                col(m, "team").generated = Some(GeneratedColumn { expression: "(id + 1)".into(), kind: GeneratedKind::Stored })
            }),
            ("column generated kind", |m| {
                col(m, "team").generated = Some(GeneratedColumn { expression: "(id + 1)".into(), kind: GeneratedKind::Virtual })
            }),
            ("column storage", |m| {
                col(m, "team").storage = Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Plain })
            }),
            ("column compression", |m| col(m, "team").compression = Some(ColumnCompression::Lz4)),
        ];
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = sample();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
        // The type's default storage is derived from the column's type, not compared.
        let mut m = sample();
        col(&mut m, "team").storage = Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Extended });
        let mut other = m.clone();
        col(&mut other, "team").storage.as_mut().expect("storage").type_default = StorageMode::Plain;
        assert_eq!(fingerprint(&m), fingerprint(&other));
    }

    fn with_views() -> Model {
        let mut m = sample();
        let vname = QualName::new("app", "active_users");
        let column = ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None };
        m.views.insert(
            vname.clone(),
            View {
                name: vname,
                definition: " SELECT id\n   FROM app.users;".into(),
                columns: vec![column.clone()],
                comment: Some("active".into()),
                options: ViewOptions { security_invoker: true, ..Default::default() },
                dependencies: vec![Dependency { name: t(), columns: vec!["id".into()] }],
                routine_dependencies: Vec::new(),
            },
        );
        let mvname = QualName::new("app", "user_counts");
        m.materialized_views.insert(
            mvname.clone(),
            MaterializedView {
                name: mvname,
                definition: " SELECT count(*) AS n\n   FROM app.users;".into(),
                columns: vec![ViewColumn { name: "n".into(), type_name: "bigint".into(), type_ref: None }],
                comment: None,
                populated: true,
                reloptions: vec!["fillfactor=70".into()],
                indexes: vec![Index {
                    name: "user_counts_n_idx".into(),
                    definition: "CREATE INDEX user_counts_n_idx ON app.user_counts USING btree (n)".into(),
                    unique: false,
                    columns: vec!["n".into()],
                    comment: Some("n".into()),
                    on_partitioned_table: false,
                }],
                dependencies: vec![],
                routine_dependencies: Vec::new(),
            },
        );
        m
    }

    fn routine(name: &str, arg: &str, result: Option<&str>) -> Routine {
        Routine {
            name: QualName::new("app", name),
            args: vec![RoutineArg { mode: ArgMode::In, name: Some("a".into()), type_name: arg.into(), type_ref: None }],
            result: result.map(str::to_owned),
            result_ref: None,
            language: "sql".into(),
            volatility: Volatility::Immutable,
            strict: true,
            security_definer: false,
            leakproof: false,
            parallel_safety: ParallelSafety::Safe,
            cost: "5".into(),
            rows: "0".into(),
            config: vec!["search_path=app".into()],
            body: "SELECT a".into(),
            sql_body: false,
            comment: Some("a routine".into()),
            dependencies: vec![Dependency { name: t(), columns: vec![] }],
        }
    }

    fn with_routines() -> Model {
        let mut m = sample();
        let f = routine("f", "integer", Some("integer"));
        m.functions.insert(RoutineId::new(f.name.clone(), vec!["integer".into()]), f);
        let p = routine("p", "integer", None);
        m.procedures.insert(RoutineId::new(p.name.clone(), vec!["integer".into()]), p);
        m
    }

    #[test]
    fn functions_and_procedures_enter_the_fingerprint_only_when_present() {
        let base = fingerprint(&with_routines());
        let text = canonical(&with_routines());
        assert!(text.contains("function 3:app 1:f 3:sql immutable t f f safe 1:5 1:0 + 7:integer 1 in + 1:a 7:integer 1 15:search_path=app 8:SELECT a f + 9:a routine"), "{text}");
        assert!(text.contains("procedure 3:app 1:p 3:sql immutable t f f safe 1:5 1:0 - 1 in + 1:a 7:integer 1 15:search_path=app 8:SELECT a f + 9:a routine"), "{text}");
        // A model without them writes no routine records, so its fingerprint is unchanged.
        assert!(!canonical(&sample()).contains("function") && !canonical(&sample()).contains("procedure"));
        let same: Vec<(&str, Edit)> = vec![
            ("function arg type_ref", |m| m.functions.values_mut().for_each(|r| r.args[0].type_ref = Some(t()))),
            ("function result_ref", |m| m.functions.values_mut().for_each(|r| r.result_ref = Some(t()))),
            ("function dependencies", |m| m.functions.values_mut().for_each(|r| r.dependencies.clear())),
            ("procedure dependencies", |m| m.procedures.values_mut().for_each(|r| r.dependencies.clear())),
        ];
        for (what, change) in same {
            let mut m = with_routines();
            change(&mut m);
            assert_eq!(fingerprint(&m), base, "{what}");
        }
        let changes: Vec<(&str, Edit)> = vec![
            ("function body", |m| m.functions.values_mut().for_each(|r| r.body = "SELECT a + 1".into())),
            ("function sql body", |m| m.functions.values_mut().for_each(|r| r.sql_body = true)),
            ("function language", |m| m.functions.values_mut().for_each(|r| r.language = "plpgsql".into())),
            ("function volatility", |m| m.functions.values_mut().for_each(|r| r.volatility = Volatility::Volatile)),
            ("function strict", |m| m.functions.values_mut().for_each(|r| r.strict = false)),
            ("function security definer", |m| m.functions.values_mut().for_each(|r| r.security_definer = true)),
            ("function leakproof", |m| m.functions.values_mut().for_each(|r| r.leakproof = true)),
            ("function parallel", |m| m.functions.values_mut().for_each(|r| r.parallel_safety = ParallelSafety::Restricted)),
            ("function cost", |m| m.functions.values_mut().for_each(|r| r.cost = "10".into())),
            ("function rows", |m| m.functions.values_mut().for_each(|r| r.rows = "10".into())),
            ("function config", |m| m.functions.values_mut().for_each(|r| r.config.clear())),
            ("function comment", |m| m.functions.values_mut().for_each(|r| r.comment = None)),
            ("function arg name", |m| m.functions.values_mut().for_each(|r| r.args[0].name = Some("b".into()))),
            ("function arg mode", |m| m.functions.values_mut().for_each(|r| r.args[0].mode = ArgMode::Out)),
            ("function result", |m| m.functions.values_mut().for_each(|r| r.result = Some("bigint".into()))),
            ("procedure body", |m| m.procedures.values_mut().for_each(|r| r.body = "SELECT 2".into())),
        ];
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = with_routines();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
    }

    #[test]
    fn views_and_matviews_enter_the_fingerprint_only_when_present() {
        let base = fingerprint(&with_views());
        let text = canonical(&with_views());
        assert!(text.contains("view 3:app 12:active_users 29: SELECT id\n   FROM app.users; + 6:active f t -"), "{text}");
        assert!(text.contains("materialized_view 3:app 11:user_counts 40: SELECT count(*) AS n\n   FROM app.users; -\n"), "{text}");
        assert!(text.contains("materialized_view_options 1 13:fillfactor=70"), "{text}");
        assert!(text.contains("materialized_view_index 17:user_counts_n_idx"), "{text}");
        // A model without them writes no view records, so its fingerprint is unchanged.
        assert!(!canonical(&sample()).contains("view"));
        // Ignored: derived columns/dependencies and data state (populated).
        let same: Vec<(&str, Edit)> = vec![
            ("view columns", |m| m.views.values_mut().for_each(|v| v.columns.clear())),
            ("view dependencies", |m| m.views.values_mut().for_each(|v| v.dependencies.clear())),
            ("view routine dependencies", |m| m.views.values_mut().for_each(|v| v.routine_dependencies.clear())),
            ("matview columns", |m| m.materialized_views.values_mut().for_each(|v| v.columns.clear())),
            ("matview dependencies", |m| m.materialized_views.values_mut().for_each(|v| v.dependencies.clear())),
            ("matview routine dependencies", |m| m.materialized_views.values_mut().for_each(|v| v.routine_dependencies.clear())),
            ("matview populated", |m| m.materialized_views.values_mut().for_each(|v| v.populated = false)),
        ];
        for (what, change) in same {
            let mut m = with_views();
            change(&mut m);
            assert_eq!(fingerprint(&m), base, "{what}");
        }
        let changes: Vec<(&str, Edit)> = vec![
            ("view definition", |m| m.views.values_mut().for_each(|v| v.definition.push_str(" WHERE true;"))),
            ("view comment", |m| m.views.values_mut().for_each(|v| v.comment = None)),
            ("view security_invoker", |m| m.views.values_mut().for_each(|v| v.options.security_invoker = false)),
            ("view security_barrier", |m| m.views.values_mut().for_each(|v| v.options.security_barrier = true)),
            ("view check option", |m| m.views.values_mut().for_each(|v| v.options.check_option = Some(CheckOption::Local))),
            ("matview definition", |m| m.materialized_views.values_mut().for_each(|v| v.definition.push_str(" WHERE true;"))),
            ("matview comment", |m| m.materialized_views.values_mut().for_each(|v| v.comment = Some("c".into()))),
            ("matview reloptions", |m| m.materialized_views.values_mut().for_each(|v| v.reloptions.clear())),
            ("matview index definition", |m| {
                m.materialized_views.values_mut().for_each(|v| v.indexes[0].definition.push_str(" WHERE (n > 0)"))
            }),
            ("matview index comment", |m| m.materialized_views.values_mut().for_each(|v| v.indexes[0].comment = None)),
            ("matview index dropped", |m| m.materialized_views.values_mut().for_each(|v| v.indexes.clear())),
        ];
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = with_views();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
    }
    fn trigger(name: &str, definition: &str, enabled: TriggerEnabled, comment: Option<&str>) -> Trigger {
        Trigger {
            name: name.into(),
            definition: definition.into(),
            enabled,
            function: RoutineId::new(QualName::new("app", "trg"), vec![]),
            comment: comment.map(Into::into),
            dependencies: vec![Dependency { name: t(), columns: vec!["id".into()] }],
        }
    }

    #[test]
    fn triggers_enter_the_fingerprint_only_when_present() {
        let mut m = sample();
        assert!(!canonical(&m).contains("trigger"));
        table(&mut m).triggers.push(trigger(
            "audit",
            "CREATE TRIGGER audit AFTER INSERT ON app.users FOR EACH ROW EXECUTE FUNCTION app.trg()",
            TriggerEnabled::Disabled,
            Some("audits"),
        ));
        let base = fingerprint(&m);
        let text = canonical(&m);
        assert!(
            text.contains(
                "trigger 5:audit 86:CREATE TRIGGER audit AFTER INSERT ON app.users FOR EACH ROW EXECUTE FUNCTION app.trg() disabled + 6:audits"
            ),
            "{text}"
        );
        // Ignored: derived function and dependencies, and trigger order is by name.
        let same: Vec<(&str, Edit)> = vec![
            ("trigger function", |m| table(m).triggers[0].function = RoutineId::new(QualName::new("app", "other"), vec![])),
            ("trigger dependencies", |m| table(m).triggers[0].dependencies.clear()),
        ];
        for (what, change) in same {
            let mut m = m.clone();
            change(&mut m);
            assert_eq!(fingerprint(&m), base, "{what}");
        }
        let mut reordered = m.clone();
        table(&mut reordered).triggers.push(trigger(
            "before",
            "CREATE TRIGGER before BEFORE UPDATE ON app.users FOR EACH ROW EXECUTE FUNCTION app.trg()",
            TriggerEnabled::Origin,
            None,
        ));
        let expected = fingerprint(&reordered);
        let mut swapped = reordered.clone();
        table(&mut swapped).triggers.reverse();
        assert_eq!(fingerprint(&swapped), expected, "trigger order");
        let changes: Vec<(&str, Edit)> = vec![
            ("trigger definition", |m| table(m).triggers[0].definition.push_str(" WHEN (true)")),
            ("trigger enabled", |m| table(m).triggers[0].enabled = TriggerEnabled::Replica),
            ("trigger comment", |m| table(m).triggers[0].comment = None),
            ("trigger dropped", |m| table(m).triggers.clear()),
        ];
        let mut seen = std::collections::BTreeSet::from([base.clone()]);
        for (what, change) in changes {
            let mut m = m.clone();
            change(&mut m);
            let fp = fingerprint(&m);
            assert_ne!(fp, base, "{what}");
            assert!(seen.insert(fp), "{what}: same fingerprint as another change");
        }
    }

}
