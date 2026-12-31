//! The schema model: what pgmig knows about a database, as read from its catalog.
//!
//! Object bodies hold exactly what the server prints (`format_type`, `pg_get_expr`, ...), so two
//! objects are equal when Postgres would print them identically.
//!
//! # Serialization
//!
//! Every type is serde-serializable, with a representation that is part of pgmig's interface (the
//! JSON output and the language packages read it): fields keep their Rust names, enums without data
//! are snake_case strings (`"primary_key"`), a [`QualName`] is `{"schema": ..., "name": ...}`, and
//! the maps of a [`Model`] are lists of their objects in key order (each object carries its own
//! name, and a `QualName` cannot be a JSON object key). Text the server printed stays a string.
//! `views`, `materialized_views`, `functions` and `procedures` are left out when empty, so a model
//! without them keeps the JSON it had; JSON without them reads as empty maps.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

mod fingerprint;
mod object;
pub use fingerprint::{FORMAT as FINGERPRINT_FORMAT, canonical, fingerprint};
pub use object::Object;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    #[serde(with = "as_list")]
    pub schemas: BTreeMap<String, Schema>,
    #[serde(with = "as_list")]
    pub tables: BTreeMap<QualName, Table>,
    #[serde(with = "as_list")]
    pub enums: BTreeMap<QualName, Enum>,
    /// Standalone sequences, including those `OWNED BY` a column (a `serial` column's sequence).
    /// Identity columns' sequences are not here: they belong to the column ([`Column::identity`]).
    #[serde(with = "as_list")]
    pub sequences: BTreeMap<QualName, Sequence>,
    /// Absent from older JSON: none.
    #[serde(default, with = "as_list")]
    pub domains: BTreeMap<QualName, Domain>,
    /// Composite types made with `CREATE TYPE ... AS (...)`, not tables' row types. Absent from
    /// older JSON: none.
    #[serde(default, with = "as_list")]
    pub composites: BTreeMap<QualName, Composite>,
    /// Installed extensions (`pg_extension`), by name. Objects an extension owns are not in the
    /// model (see `pgmig_inspect`): no table, type or sequence of one appears here, so a schema
    /// using `citext` keeps its columns but not the `citext` type. `plpgsql`, installed in every
    /// database, is not here either. Absent from older JSON: none.
    #[serde(default, with = "as_list")]
    pub extensions: BTreeMap<String, Extension>,
    /// Views (`pg_class.relkind = 'v'`), by qualified name. Absent from older JSON: none. Left out
    /// of JSON when empty, so a model without views keeps the JSON it had.
    #[serde(default, with = "as_list", skip_serializing_if = "BTreeMap::is_empty")]
    pub views: BTreeMap<QualName, View>,
    /// Materialized views (`pg_class.relkind = 'm'`), by qualified name. Absent from older JSON:
    /// none. Left out of JSON when empty, so a model without them keeps the JSON it had.
    #[serde(default, with = "as_list", skip_serializing_if = "BTreeMap::is_empty")]
    pub materialized_views: BTreeMap<QualName, MaterializedView>,
    /// Functions (`pg_proc.prokind = 'f'`), by signature (schema, name and input argument types),
    /// so overloads are distinct. Absent from older JSON: none. Left out of JSON when empty, so a
    /// model without them keeps the JSON it had.
    #[serde(default, with = "as_list", skip_serializing_if = "BTreeMap::is_empty")]
    pub functions: BTreeMap<RoutineId, Routine>,
    /// Procedures (`pg_proc.prokind = 'p'`), by signature, as for [`Model::functions`].
    #[serde(default, with = "as_list", skip_serializing_if = "BTreeMap::is_empty")]
    pub procedures: BTreeMap<RoutineId, Routine>,
    /// The server names `NOT NULL` constraints (Postgres 18 and later, pgmem), so a column without a
    /// [`Column::not_null_name`] has the name the server gives by itself. When false, the names are not
    /// known and are not compared. Absent from older JSON, and left out of it when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub names_not_null: bool,
    /// The casts beyond the built-in ones (`CREATE CAST`, and those of extensions). pgmig does not
    /// manage casts: they only say how a column's type can change, so neither the diff nor the
    /// fingerprint compares them. Absent from older JSON, and left out of it when empty.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub casts: BTreeSet<UserCast>,
}

/// A row of `pg_cast`: both types as `format_type(oid, NULL)` prints them, without a type modifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UserCast {
    pub source: String,
    pub target: String,
}

/// A view (`pg_class.relkind = 'v'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub name: QualName,
    /// `pg_get_viewdef(c.oid, true)`: the pretty-printed `SELECT`, with the leading space and
    /// trailing semicolon the server prints.
    pub definition: String,
    /// The view's columns in `attnum` order (dropped columns left out), used by the diff to decide
    /// whether a body change can be `CREATE OR REPLACE VIEW` (same names and types in the existing
    /// positions) or needs a drop and recreate.
    pub columns: Vec<ViewColumn>,
    /// `obj_description` of the view.
    pub comment: Option<String>,
    /// The view's options from `pg_class.reloptions` (`security_barrier`, `security_invoker`,
    /// `check_option`).
    pub options: ViewOptions,
    /// The modeled objects the view's query references, from `pg_depend` for its `_RETURN` rule
    /// (`pg_rewrite`), by name with the referenced columns. Used to order plan statements; not
    /// compared by the diff or the fingerprint.
    pub dependencies: Vec<Dependency>,
    /// The functions and procedures the view's query calls, from `pg_depend` for its `_RETURN`
    /// rule (`pg_rewrite`, `refclassid = 'pg_proc'`), by signature. Used to order plan statements;
    /// derived from the definition, so not compared by the diff or the fingerprint. Absent from
    /// older JSON, and left out of it when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routine_dependencies: Vec<RoutineId>,
}

/// A view's or materialized view's column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewColumn {
    pub name: String,
    /// `format_type(atttypid, atttypmod)`.
    pub type_name: String,
    /// The user-defined type the column uses, as for [`Column::type_ref`]; `None` for types in
    /// system schemas.
    pub type_ref: Option<QualName>,
}

impl ViewColumn {
    /// Whether two column lists can be replaced in place (`CREATE OR REPLACE VIEW`): the desired
    /// columns keep every existing position's name and type and may only append new columns at
    /// the end. Postgres refuses the replace otherwise (`42P16`).
    pub fn replaceable(old: &[ViewColumn], new: &[ViewColumn]) -> bool {
        old.len() <= new.len() && old.iter().zip(new).all(|(a, b)| a.name == b.name && a.type_name == b.type_name)
    }
}

/// A view's options, as stored in `pg_class.reloptions`. The defaults are absent (`false`, no
/// `check_option`), so an option set to false compares equal to an unset one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ViewOptions {
    #[serde(default)]
    pub security_barrier: bool,
    #[serde(default)]
    pub security_invoker: bool,
    #[serde(default)]
    pub check_option: Option<CheckOption>,
}

impl ViewOptions {
    pub fn is_default(&self) -> bool {
        *self == ViewOptions::default()
    }

    /// The non-default options as `WITH (...)` entries (`security_barrier=true`,
    /// `check_option=local`), in a fixed order.
    pub fn entries(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.security_barrier {
            out.push("security_barrier=true".to_owned());
        }
        if self.security_invoker {
            out.push("security_invoker=true".to_owned());
        }
        if let Some(option) = self.check_option {
            out.push(format!("check_option={}", option.as_sql()));
        }
        out
    }
}

/// `WITH CHECK OPTION` for a view (`reloptions` `check_option`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOption {
    /// `check_option=local`.
    Local,
    /// `check_option=cascaded`.
    Cascaded,
}

impl CheckOption {
    pub fn as_sql(self) -> &'static str {
        match self {
            CheckOption::Local => "local",
            CheckOption::Cascaded => "cascaded",
        }
    }
}

/// A materialized view (`pg_class.relkind = 'm'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedView {
    pub name: QualName,
    /// `pg_get_viewdef(c.oid, true)`, or `pg_matviews.definition` where `pg_get_viewdef` cannot
    /// read a materialized view (tinkworks/pgmem#372); both print the same pretty form, with the
    /// leading space and trailing semicolon the server prints.
    pub definition: String,
    /// Columns in `attnum` order.
    pub columns: Vec<ViewColumn>,
    /// `obj_description` of the materialized view.
    pub comment: Option<String>,
    /// `pg_matviews.ispopulated`: false for a materialized view created `WITH NO DATA` that has
    /// not been refreshed (tinkworks/pgmem#373: pgmem's `pg_class.relispopulated` is always true).
    /// It selects `WITH [NO] DATA` when the plan creates the view; it is data state, so the diff
    /// and fingerprint do not compare existing views by it.
    pub populated: bool,
    /// Storage parameters (`pg_class.reloptions`), each as the server prints it (`fillfactor=70`),
    /// sorted in byte order so option order is not a difference.
    pub reloptions: Vec<String>,
    /// Indexes on the materialized view, by name (no constraint owns them).
    pub indexes: Vec<Index>,
    /// The modeled objects the view's query references, as for [`View::dependencies`].
    pub dependencies: Vec<Dependency>,
    /// The functions and procedures the view's query calls, as for
    /// [`View::routine_dependencies`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routine_dependencies: Vec<RoutineId>,
}

impl MaterializedView {
    pub fn column(&self, name: &str) -> Option<&ViewColumn> {
        self.columns.iter().find(|c| c.name == name)
    }

    pub fn index(&self, name: &str) -> Option<&Index> {
        self.indexes.iter().find(|i| i.name == name)
    }
}

/// A modeled object a view's or materialized view's query references, from `pg_depend` for its
/// `_RETURN` rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub name: QualName,
    /// The referenced columns of a relation (`pg_depend.refobjsubid > 0`), by `attname`, once
    /// each. Empty for type references and whole-relation references.
    #[serde(default)]
    pub columns: Vec<String>,
}

/// A function's or procedure's identity: its schema-qualified name and input argument types
/// (IN, INOUT and VARIADIC arguments; OUT arguments do not identify a routine in Postgres), as
/// `format_type` prints them. Overloads differ in `args`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RoutineId {
    pub name: QualName,
    pub args: Vec<String>,
}

impl RoutineId {
    pub fn new(name: QualName, args: Vec<String>) -> RoutineId {
        RoutineId { name, args }
    }
}

impl fmt::Display for RoutineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.name, self.args.join(", "))
    }
}

/// A function (`pg_proc.prokind = 'f'`) or procedure (`'p'`). Both share the shape; procedures
/// have no return type (`result` and `result_ref` are `None`) and Postgres accepts no volatility,
/// strictness, parallel, cost or rows attributes on them.
///
/// The body is `prosrc` as written (`pg_get_functiondef`'s `AS` text), compared verbatim, or the
/// SQL-standard `BEGIN ATOMIC ... END` body from `pg_get_function_sqlbody` when [`Routine::sql_body`]
/// is true. pgmem flattens `BEGIN ATOMIC` into `prosrc` and lacks `pg_get_function_sqlbody`
/// (tinkworks/pgmem#387), so there it is modeled as a string body.
/// Argument defaults are not modeled yet: pgmem prints string defaults as `false` and does not
/// expose `pg_get_function_arg_default` (tinkworks/pgmem#384).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routine {
    pub name: QualName,
    /// Arguments in call order, with their modes, names and types.
    pub args: Vec<RoutineArg>,
    /// `pg_get_function_result`: `integer`, `SETOF text`, `TABLE(a integer)`, ...; `None` for a
    /// procedure.
    pub result: Option<String>,
    /// The user-defined type the result is (or is a set of), as for [`Column::type_ref`]; `None`
    /// for system types and procedures.
    pub result_ref: Option<QualName>,
    /// `pg_language.lanname`.
    pub language: String,
    pub volatility: Volatility,
    /// `proisstrict` (`STRICT` / `RETURNS NULL ON NULL INPUT`).
    pub strict: bool,
    /// `prosecdef` (`SECURITY DEFINER`).
    pub security_definer: bool,
    /// `proleakproof` (`LEAKPROOF`).
    pub leakproof: bool,
    /// `proparallel`.
    pub parallel_safety: ParallelSafety,
    /// `procost` as the server prints it (`100`, `5`).
    pub cost: String,
    /// `prorows` as the server prints it (`0`, `1000`, `10`).
    pub rows: String,
    /// `proconfig`, each entry as the server prints it (`search_path=public, pg_catalog`), sorted
    /// in byte order so option order is not a difference.
    pub config: Vec<String>,
    /// `prosrc`, or `pg_get_function_sqlbody` for a SQL-standard `BEGIN ATOMIC` body: the
    /// function body text.
    pub body: String,
    /// The body is a SQL-standard `BEGIN ATOMIC ... END` body (`prosqlbody IS NOT NULL`), emitted
    /// without `AS $tag$...$tag$`. Absent from older JSON, and left out of it when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sql_body: bool,
    /// `obj_description` of the routine.
    pub comment: Option<String>,
    /// The modeled objects the routine references in its signature (argument and result types, and
    /// `pg_depend` entries: a SQL-standard body's relations, with their columns), by name. Used to
    /// order plan statements; not compared by the diff or the fingerprint.
    pub dependencies: Vec<Dependency>,
    /// The functions and procedures a SQL-standard body (or an argument default) calls, from
    /// `pg_depend`, as for [`View::routine_dependencies`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routine_dependencies: Vec<RoutineId>,
}

impl Routine {
    /// The input argument types that identify the routine: every argument except `OUT`, as
    /// `format_type` prints them.
    pub fn input_types(&self) -> Vec<String> {
        self.args.iter().filter(|a| a.mode != ArgMode::Out).map(|a| a.type_name.clone()).collect()
    }

    /// The routine's identity.
    pub fn id(&self) -> RoutineId {
        RoutineId { name: self.name.clone(), args: self.input_types() }
    }

    /// Whether the function returns a set (`SETOF` or `TABLE`), so `ROWS` applies.
    pub fn returns_set(&self) -> bool {
        self.result.as_deref().is_some_and(|r| r.starts_with("SETOF ") || r.starts_with("TABLE("))
    }

    /// Whether `CREATE OR REPLACE` can change `self` into `new`: the return type and argument
    /// list (modes, names and types) are unchanged. Postgres refuses replacing a function whose
    /// return type or input parameter names change (`42P13`); other changes in identity (input
    /// types) are different keys and are dropped and created instead.
    pub fn replaceable(&self, new: &Routine) -> bool {
        self.result == new.result && self.args == new.args
    }
}

/// A routine argument's mode (`pg_proc.proargmodes`; `IN` when the array is NULL).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgMode {
    #[default]
    In,
    Out,
    InOut,
    Variadic,
}

impl ArgMode {
    pub fn as_sql(self) -> &'static str {
        match self {
            ArgMode::In => "",
            ArgMode::Out => "OUT ",
            ArgMode::InOut => "INOUT ",
            ArgMode::Variadic => "VARIADIC ",
        }
    }

    pub fn from_catalog(code: &str) -> Option<ArgMode> {
        match code {
            "i" => Some(ArgMode::In),
            "o" => Some(ArgMode::Out),
            "b" => Some(ArgMode::InOut),
            "v" => Some(ArgMode::Variadic),
            _ => None,
        }
    }
}

/// A routine argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineArg {
    #[serde(default)]
    pub mode: ArgMode,
    pub name: Option<String>,
    /// `format_type(oid, NULL)`.
    pub type_name: String,
    /// The user-defined type the argument uses, as for [`Column::type_ref`].
    pub type_ref: Option<QualName>,
}

/// A routine's volatility (`pg_proc.provolatile`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Volatility {
    Immutable,
    Stable,
    #[default]
    Volatile,
}

impl Volatility {
    pub fn from_catalog(code: &str) -> Option<Volatility> {
        match code {
            "i" => Some(Volatility::Immutable),
            "s" => Some(Volatility::Stable),
            "v" => Some(Volatility::Volatile),
            _ => None,
        }
    }

    pub fn as_sql(self) -> Option<&'static str> {
        match self {
            Volatility::Immutable => Some("IMMUTABLE"),
            Volatility::Stable => Some("STABLE"),
            Volatility::Volatile => None,
        }
    }
}

/// A routine's parallel safety (`pg_proc.proparallel`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParallelSafety {
    Safe,
    Restricted,
    #[default]
    Unsafe,
}

impl ParallelSafety {
    pub fn from_catalog(code: &str) -> Option<ParallelSafety> {
        match code {
            "s" => Some(ParallelSafety::Safe),
            "r" => Some(ParallelSafety::Restricted),
            "u" => Some(ParallelSafety::Unsafe),
            _ => None,
        }
    }

    pub fn as_sql(self) -> Option<&'static str> {
        match self {
            ParallelSafety::Safe => Some("PARALLEL SAFE"),
            ParallelSafety::Restricted => Some("PARALLEL RESTRICTED"),
            ParallelSafety::Unsafe => None,
        }
    }
}

impl Model {
    /// The view or materialized view named `name`, if the model has one.
    pub fn view_dependencies(&self, name: &QualName) -> Option<&[Dependency]> {
        self.views
            .get(name)
            .map(|v| v.dependencies.as_slice())
            .or_else(|| self.materialized_views.get(name).map(|m| m.dependencies.as_slice()))
    }
}

/// An installed extension (`pg_extension`). Its name is its identity (unique in a database,
/// unlike a qualified name); [`Extension::schema`] is where its objects live (`extnamespace`:
/// the schema named when it was created, movable with `SET SCHEMA` only while relocatable),
/// and [`Extension::version`] is `extversion`.
///
/// The version is recorded for visibility (inspection, JSON) but is **not** compared by the
/// diff or the fingerprint, and never planned: a desired model comes from replaying SQL in a
/// shadow database, so an unversioned `CREATE EXTENSION` records the *shadow's* default
/// version, and planning `UPDATE TO` that version against a target whose server offers a
/// different default (and no upgrade path to the shadow's) fails or loops. Managing versions
/// across backends would need the desired SQL's explicit `VERSION` to survive replay, which
/// the catalog does not record.
///
/// The schema is compared through [`extension_schema_key`], not verbatim: the two
/// backend-default namespaces, `pg_catalog` and `public`, compare equal (see there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extension {
    pub name: String,
    pub schema: String,
    pub version: String,
}

/// The schema an extension is compared and fingerprinted by: `public` and `pg_catalog` are the
/// same key, every other schema is its own.
///
/// Where an extension's objects live by default is made by the backend, not the schema: the
/// same unqualified `CREATE EXTENSION pgcrypto` installs into `pg_catalog` on Postgres and
/// into `public` on pgmem, so comparing the recorded namespace verbatim would plan an unasked
/// `SET SCHEMA` (and fingerprint drift) between a pgmem shadow and a Postgres target — the
/// same cross-backend artifact as the version above, and for the same reason not comparable.
/// An explicitly chosen non-default schema (`WITH SCHEMA ext`) is real desired state and
/// compares normally, including planning `SET SCHEMA` to and from it.
///
/// Blind spot: a relocatable extension a user *explicitly* installs `WITH SCHEMA pg_catalog`
/// on one side and `WITH SCHEMA public` on the other compares equal here, so that move is not
/// planned. That is rare beside the backend-default case, and in the cases that matter the
/// moved objects' printed names (a `citext` column's type) still differ and surface as column
/// changes.
pub fn extension_schema_key(schema: &str) -> &str {
    if is_default_extension_schema(schema) { "pg_catalog" } else { schema }
}

/// Whether `schema` is one of the two backend-default namespaces [`extension_schema_key`]
/// identifies: `public` and `pg_catalog`. An extension recorded in either (pgcrypto in
/// `pg_catalog` on Postgres, in `public` on pgmem) is a default-installed extension: where
/// it was recorded says which backend read it, not where the schema intends it, so retention
/// and planning key on the canonical key above, never on the raw namespace.
pub fn is_default_extension_schema(schema: &str) -> bool {
    matches!(schema, "public" | "pg_catalog")
}

impl Model {
    /// The model of a freshly created database: only the `public` schema, with the comment
    /// Postgres gives it ([`PUBLIC_SCHEMA_COMMENT`]).
    pub fn empty_database() -> Model {
        let mut m = Model::default();
        m.schemas.insert("public".to_owned(), Schema { name: "public".to_owned(), comment: Some(PUBLIC_SCHEMA_COMMENT.to_owned()) });
        m
    }
}

/// The comment a new database's `public` schema carries (Postgres 15 and later).
pub const PUBLIC_SCHEMA_COMMENT: &str = "standard public schema";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct QualName {
    pub schema: String,
    pub name: String,
}

impl QualName {
    pub fn new(schema: impl Into<String>, name: impl Into<String>) -> QualName {
        QualName { schema: schema.into(), name: name.into() }
    }
}

impl fmt::Display for QualName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", quote_ident(&self.schema), quote_ident(&self.name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    pub name: String,
    /// `obj_description` of the schema.
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub name: QualName,
    /// In `attnum` order. Postgres can't reorder columns, so diffs match columns by name.
    pub columns: Vec<Column>,
    /// `obj_description` of the table.
    pub comment: Option<String>,
    /// Primary key, unique, check, foreign key and exclusion constraints defined on the table
    /// itself (not inherited), by name. `NOT NULL` is [`Column::not_null`] and
    /// [`Column::not_null_name`], not a constraint here.
    pub constraints: Vec<Constraint>,
    /// The table's indexes that no constraint owns (a primary key, unique or exclusion
    /// constraint's index is the constraint's), by name. Absent from older JSON: none.
    #[serde(default)]
    pub indexes: Vec<Index>,
    /// `PARTITION BY`: `pg_get_partkeydef` of a partitioned table (`relkind = 'p'`), such as
    /// `RANGE (id)`. Absent from older JSON, and left out of it when `None`: not partitioned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
    /// The table is a partition (`relispartition`) of another one. A partition holds only what is
    /// its own: the columns, constraints and indexes it has from its parent are the parent's, so
    /// [`Table::columns`] lists only the columns that differ from the parent's (see
    /// [`partition_column_differs`]), and its constraints and indexes only those the catalog does
    /// not mark as the parent's (on pgmem, which leaves the marks unset, those
    /// [`inherited_constraint`] and [`inherited_index`] do not match). Absent from older JSON, and
    /// left out of it when `None`: not a partition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_of: Option<PartitionOf>,
    /// A partition's copies of the indexes and primary key, unique and exclusion constraints it has
    /// from its parent, as the catalog has them on the partition (see [`Inherited`]). Empty for a
    /// table that is not a partition. Absent from older JSON, and left out of it when empty.
    #[serde(default, skip_serializing_if = "Inherited::is_empty")]
    pub inherited: Inherited,
    /// The columns whose `NOT NULL` constraint Postgres cannot rename on this table because of `INHERITS`,
    /// which the model does not hold otherwise: the table has it from a parent, or a child has the column
    /// `NOT NULL` under another name or from another parent too. Names of these are not compared. Absent
    /// from older JSON, and left out of it when empty.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub kept_not_null: BTreeSet<String>,
    /// The tables that have this one's columns through `INHERITS`, directly or not: what is added to it is added to
    /// them. Not compared. Absent from older JSON, and left out of it when empty.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub children: BTreeSet<QualName>,
    /// `UNLOGGED` (`relpersistence = 'u'`). Absent from older JSON, and left out of it when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlogged: bool,
    /// `WITH (...)`: `pg_class.reloptions`, each entry as the server prints it (`fillfactor=70`),
    /// sorted in byte order so option order is not a difference. Absent from older JSON, and left
    /// out of it when empty. A partitioned table has none (Postgres stores storage parameters only
    /// on tables with storage).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reloptions: Vec<String>,
    /// `relreplident`: the table's replica identity. Absent from older JSON: [`ReplicaIdentity::Default`].
    #[serde(default, skip_serializing_if = "ReplicaIdentity::is_default")]
    pub replica_identity: ReplicaIdentity,
}

/// A table's replica identity (`pg_class.relreplident` and, for `Index`, the index marked
/// `pg_index.indisreplident`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplicaIdentity {
    #[default]
    Default,
    Nothing,
    Full,
    /// `USING INDEX <name>`; the index is in the table's schema.
    Index(String),
}

impl ReplicaIdentity {
    pub fn is_default(&self) -> bool {
        matches!(self, ReplicaIdentity::Default)
    }
}

/// A partition's copies of its parent's indexes and of its parent's primary key, unique and
/// exclusion constraints (the parent's own and those it has from its own parent): the partition's
/// indexes attached to its parent's (`pg_inherits`), and its constraints whose `conparentid` is
/// the parent's. They are the parent's while the table is a partition, under names Postgres chose
/// (after the partition, when it created them) or the table had (when it was attached): the diff
/// does not compare them, and they are not in the fingerprint. A table detached keeps them, so the
/// diff compares them with the table it becomes. Checks and foreign keys are not here: a
/// partition's copies of those have the parent's names.
///
/// Where the catalog marks are absent, they are those the partition has defined like its
/// parent's ([`inherited_constraint`], [`inherited_index`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inherited {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<Constraint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub indexes: Vec<Index>,
    /// The names of the partition's `NOT NULL` constraints that are its parent's too but have another
    /// name than the parent's, by column: a table attached as a partition keeps the names it had.
    /// Postgres can rename neither those nor, while the partition is attached, the parent's. For a table that
    /// has columns through `INHERITS`, the names of theirs that are not the server's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub not_null: BTreeMap<String, String>,
}

impl Inherited {
    pub fn is_empty(&self) -> bool {
        self.constraints.is_empty() && self.indexes.is_empty() && self.not_null.is_empty()
    }
}

/// What a partition is a partition of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionOf {
    /// The partitioned table (`pg_inherits.inhparent`).
    pub parent: QualName,
    /// `pg_get_expr(relpartbound, oid)`: `FOR VALUES FROM (1) TO (10)`, `FOR VALUES IN ('a')`,
    /// `FOR VALUES WITH (modulus 4, remainder 0)` or `DEFAULT`.
    pub bound: String,
}

/// Whether a partition's column `child` differs from its parent's column `parent` of the same name,
/// so the partition's model lists it: a different type, `NOT NULL`, default or generated expression,
/// or a comment of its own (Postgres does not copy comments to partitions). Identity is the parent's.
pub fn partition_column_differs(child: &Column, parent: &Column) -> bool {
    partition_column_own(child, parent) || child.comment.is_some()
}

/// Whether a partition's column `child` differs from its parent's column `parent` in what Postgres
/// keeps in step with the parent (type, `NOT NULL`, default, generated expression). A column that
/// differs only by its comment is the parent's, with a comment of the partition's.
pub fn partition_column_own(child: &Column, parent: &Column) -> bool {
    child.type_name != parent.type_name
        || child.not_null != parent.not_null
        || child.default != parent.default
        || child.generated != parent.generated
}

/// Whether constraint `child` of a partition is the one it has from its parent's constraint
/// `parent`: of the same kind and definition, and for a check or foreign key of the same name (a
/// partition's primary key, unique or exclusion constraint is named after the partition).
pub fn inherited_constraint(parent: &Constraint, child: &Constraint) -> bool {
    parent.kind == child.kind
        && parent.definition == child.definition
        && (parent.name == child.name
            || matches!(child.kind, ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion))
}

/// Whether index `child` of partition `child_table` is the one it has from index `parent` of its
/// parent `parent_table` (or the one `ATTACH PARTITION` makes it): the same definition but for the
/// names and the parent's `ONLY`. Postgres names a partition's index after the partition.
pub fn inherited_index(parent_table: &QualName, parent: &Index, child_table: &QualName, child: &Index) -> bool {
    parent.unique == child.unique
        && index_body(parent_table, parent).is_some_and(|p| index_body(child_table, child).is_some_and(|c| p == c))
}

/// [`Index::definition`] after `CREATE [UNIQUE] INDEX <name> ON [ONLY] <table> `: the method,
/// columns and options. `None` when it is not in the form the server prints.
fn index_body<'a>(table: &QualName, i: &'a Index) -> Option<&'a str> {
    let d = &i.definition;
    let rest = d.strip_prefix("CREATE UNIQUE INDEX ").or_else(|| d.strip_prefix("CREATE INDEX "))?;
    let rest = rest.strip_prefix(quote_ident(&i.name).as_str())?.strip_prefix(" ON ")?;
    let rest = rest.strip_prefix("ONLY ").unwrap_or(rest);
    rest.strip_prefix(table.to_string().as_str())?.strip_prefix(' ')
}

impl Model {
    /// The columns `table` has in the database: its own, or for a partition its parent's (as it
    /// has them, recursively) with the partition's own in their place, without the parent's
    /// comments. `None` when the table, or a parent of a partition, is not in the model.
    pub fn table_columns(&self, table: &QualName) -> Option<Vec<Column>> {
        self.table_columns_within(table, self.tables.len())
    }

    fn table_columns_within(&self, table: &QualName, depth: usize) -> Option<Vec<Column>> {
        let t = self.tables.get(table)?;
        let Some(p) = &t.partition_of else { return Some(t.columns.clone()) };
        let parent = self.table_columns_within(&p.parent, depth.checked_sub(1)?)?;
        Some(
            parent
                .into_iter()
                .map(|c| match t.column(&c.name) {
                    Some(own) => own.clone(),
                    None => Column { comment: None, ..c },
                })
                .map(|c| {
                    let name = self.not_null_constraint(table, &c.name).filter(|n| *n != default_not_null_name(&table.name, &c.name));
                    Column { not_null_name: name, ..c }
                })
                .collect(),
        )
    }

    /// The name of the `NOT NULL` constraint `column` of `table` has in the database, for a partition
    /// also when it is its parent's. `None` when the column can be null or is not in the model, and
    /// when the server does not name them ([`Model::names_not_null`]).
    pub fn not_null_constraint(&self, table: &QualName, column: &str) -> Option<String> {
        if !self.names_not_null {
            return None;
        }
        // The table and what it is a partition of, nearest first.
        let chain: Vec<&Table> = self.tables.get(table).into_iter().chain(self.partition_ancestors(table)).collect();
        // A partition lists a column only where it differs from its parent's.
        let not_null = |from: usize| chain[from..].iter().find_map(|t| t.column(column)).is_some_and(|c| c.not_null);
        if !not_null(0) {
            return None;
        }
        for (i, t) in chain.iter().enumerate() {
            if let Some(name) = t.inherited.not_null.get(column) {
                return Some(name.clone());
            }
            if !not_null(i + 1) {
                let own = t.column(column).and_then(|c| c.not_null_name.clone());
                return Some(own.unwrap_or_else(|| default_not_null_name(&t.name.name, column)));
            }
        }
        None
    }

    /// The columns of `table` whose `NOT NULL` constraint has this name ([`Model::not_null_constraint`]).
    pub fn not_null_columns_named(&self, table: &QualName, name: &str) -> Vec<String> {
        let columns = self.table_columns(table).into_iter().flatten().map(|c| c.name);
        columns.filter(|c| self.not_null_constraint(table, c).as_deref() == Some(name)).collect()
    }

    /// The tables `table` is a partition of, nearest first (none for a table that is not a
    /// partition). Stops at a parent the model does not have.
    pub fn partition_ancestors(&self, table: &QualName) -> Vec<&Table> {
        let mut out: Vec<&Table> = Vec::new();
        let mut at = self.tables.get(table);
        while let Some(p) = at.and_then(|t| t.partition_of.as_ref()) {
            let Some(parent) = self.tables.get(&p.parent) else { break };
            if out.iter().any(|t| t.name == parent.name) {
                break;
            }
            out.push(parent);
            at = Some(parent);
        }
        out
    }
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    pub fn constraint(&self, name: &str) -> Option<&Constraint> {
        self.constraints.iter().find(|c| c.name == name)
    }

    pub fn index(&self, name: &str) -> Option<&Index> {
        self.indexes.iter().find(|i| i.name == name)
    }
}

/// An index no constraint owns. Its body is [`Index::definition`], as the server prints it; the
/// other fields are read from the catalog alongside it so the planner can order steps, and say
/// nothing the definition doesn't.
///
/// An index always lives in its table's schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    /// `pg_get_indexdef`: the whole `CREATE [UNIQUE] INDEX <name> ON <schema>.<table> USING
    /// <method> (...)` statement, with `INCLUDE`, `NULLS NOT DISTINCT`, `WITH (...)` and `WHERE`.
    pub definition: String,
    /// `indisunique`.
    pub unique: bool,
    /// The table columns the index uses: its key and `INCLUDE` columns (`indkey`), then those its
    /// expressions and predicate use (`pg_depend`), each once.
    pub columns: Vec<String>,
    /// `obj_description` of the index.
    pub comment: Option<String>,
    /// The table is partitioned (`relkind = 'p'`): `CREATE INDEX CONCURRENTLY` is not allowed on it.
    /// Absent from older JSON, and left out of it when false: not partitioned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_partitioned_table: bool,
    /// The functions its expressions and predicate call, from `pg_depend`, by signature, so the diff
    /// builds it again when one is dropped and the planner orders it after them. Derived from
    /// [`Index::definition`]; not compared by the diff or the fingerprint. Absent from older JSON, and
    /// left out of it when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<RoutineId>,
}

/// `pg_constraint.contype`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintKind {
    PrimaryKey,
    Unique,
    Check,
    ForeignKey,
    Exclusion,
}

/// A table constraint. Its body is [`Constraint::definition`], as the server prints it; the other
/// fields are read from the catalog alongside it so the planner can order steps, and say nothing
/// the definition doesn't.
///
/// A constraint always lives in its table's schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Constraint {
    pub name: String,
    pub kind: ConstraintKind,
    /// `pg_get_constraintdef`, including `DEFERRABLE`, `INITIALLY DEFERRED` and `NOT VALID`.
    pub definition: String,
    /// `condeferrable`.
    pub deferrable: bool,
    /// `condeferred` (`INITIALLY DEFERRED`).
    pub deferred: bool,
    /// `convalidated`: false for `NOT VALID` (and `NOT ENFORCED`) constraints.
    pub validated: bool,
    /// The constrained columns (`conkey`); for a check, the columns its expression uses.
    pub columns: Vec<String>,
    /// What a foreign key references.
    pub references: Option<References>,
    /// `obj_description` of the constraint.
    pub comment: Option<String>,
    /// `pg_get_indexdef` of the index a primary key or unique constraint owns (`conindid`): the
    /// `CREATE UNIQUE INDEX <name> ON <schema>.<table> USING <method> (...)` that builds it on its
    /// own, which a plan can run `CONCURRENTLY` and then attach with `USING INDEX`. It says nothing
    /// [`Constraint::definition`] doesn't. `None` for other constraints; absent from older JSON, and
    /// left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_definition: Option<String>,
    /// The table is partitioned (`relkind = 'p'`): `USING INDEX` and `CREATE INDEX CONCURRENTLY`
    /// are not allowed on it. Absent from older JSON, and left out of it when false: not
    /// partitioned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_partitioned_table: bool,
    /// The functions a check's expression calls, or the expressions and predicate of an exclusion
    /// constraint's index, as for [`Index::functions`]. Empty for other constraints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<RoutineId>,
}

/// The referenced side of a foreign key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct References {
    pub table: QualName,
    /// `confkey`.
    pub columns: Vec<String>,
    /// The primary key, unique or exclusion constraint whose index the foreign key uses: the
    /// index's name (`conindid`), which is the constraint's when a constraint owns it. `None` when
    /// the catalog doesn't say.
    pub constraint: Option<String>,
}

impl Constraint {
    /// [`Constraint::definition`] without `DEFERRABLE` and `INITIALLY DEFERRED`, which the server
    /// prints after the body and before `NOT ENFORCED` / `NOT VALID`. Two constraints whose
    /// definitions differ only there differ only in deferrability.
    pub fn definition_without_deferrability(&self) -> String {
        let (mut body, tail) = [" NOT ENFORCED", " NOT VALID"]
            .iter()
            .find_map(|t| self.definition.strip_suffix(t).map(|b| (b, *t)))
            .unwrap_or((self.definition.as_str(), ""));
        if self.deferred {
            body = body.strip_suffix(" INITIALLY DEFERRED").unwrap_or(body);
        }
        if self.deferrable {
            body = body.strip_suffix(" DEFERRABLE").unwrap_or(body);
        }
        format!("{body}{tail}")
    }
}

/// An enum type (`pg_type.typtype = 'e'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enum {
    pub name: QualName,
    /// `pg_enum.enumlabel` in `enumsortorder` order.
    pub labels: Vec<String>,
    /// `obj_description` of the type.
    pub comment: Option<String>,
}

/// A domain (`pg_type.typtype = 'd'`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Domain {
    pub name: QualName,
    /// `format_type(typbasetype, typtypmod)`.
    pub base_type: String,
    /// The user-defined type the domain is over (the element type for an array), as for
    /// [`Column::type_ref`]; `None` for types in system schemas.
    pub base_ref: Option<QualName>,
    /// `COLLATE`: the domain's collation when it differs from its base type's (`typcollation`).
    pub collation: Option<QualName>,
    /// `pg_get_expr(typdefaultbin, 0)`.
    pub default: Option<String>,
    /// The functions the default calls, as for [`Column::default_functions`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_functions: Vec<RoutineId>,
    /// `typnotnull`.
    pub not_null: bool,
    /// The domain's check constraints, by name (`NOT NULL` is [`Domain::not_null`]).
    pub constraints: Vec<DomainConstraint>,
    /// `obj_description` of the type.
    pub comment: Option<String>,
}

impl Domain {
    pub fn constraint(&self, name: &str) -> Option<&DomainConstraint> {
        self.constraints.iter().find(|c| c.name == name)
    }

    /// The names its constraints have, or are given when it is made: no `NOT NULL` of a table in the schema is
    /// given one of them. Postgres 17 and later name a domain's `NOT NULL` too, `<domain>_not_null`.
    pub fn constraint_names(&self) -> impl Iterator<Item = String> {
        const SUFFIX: &str = "_not_null";
        let name = &self.name.name;
        let not_null = self.not_null.then(|| format!("{}{SUFFIX}", &name[..name.floor_char_boundary(63 - SUFFIX.len())]));
        self.constraints.iter().map(|c| c.name.clone()).chain(not_null)
    }

    /// The base type as `CREATE DOMAIN ... AS` writes it: [`Domain::base_type`] and its `COLLATE`.
    pub fn base_type_clause(&self) -> String {
        match &self.collation {
            Some(c) => format!("{} COLLATE {c}", self.base_type),
            None => self.base_type.clone(),
        }
    }
}

/// A check constraint of a domain. It lives in the domain's schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainConstraint {
    pub name: String,
    /// `pg_get_constraintdef`: `CHECK (...)`, with `NOT VALID` when it is not validated.
    pub definition: String,
    /// `convalidated`: false for `NOT VALID`.
    pub validated: bool,
    /// `obj_description` of the constraint.
    pub comment: Option<String>,
    /// The functions its expression calls, as for [`Constraint::functions`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<RoutineId>,
}

impl DomainConstraint {
    /// [`DomainConstraint::definition`] without `NOT VALID`: two constraints whose bodies are equal
    /// differ at most in [`DomainConstraint::validated`].
    pub fn body(&self) -> &str {
        self.definition.strip_suffix(" NOT VALID").unwrap_or(&self.definition)
    }
}

/// A composite type made with `CREATE TYPE ... AS (...)`: `pg_type.typtype = 'c'` whose
/// relation is of kind `c` (a table's row type is the table's, not one of these).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Composite {
    pub name: QualName,
    /// In `attnum` order. Postgres can't reorder attributes, so diffs match them by name.
    pub attributes: Vec<Attribute>,
    /// `obj_description` of the type.
    pub comment: Option<String>,
}

impl Composite {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// An attribute of a [`Composite`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribute {
    pub name: String,
    /// `format_type(atttypid, atttypmod)`.
    pub type_name: String,
    /// As [`Column::type_ref`].
    pub type_ref: Option<QualName>,
    /// `COLLATE`: the attribute's collation when it differs from its type's (`attcollation`).
    pub collation: Option<QualName>,
    /// `col_description` of the attribute.
    pub comment: Option<String>,
}

impl Attribute {
    /// The attribute's type as `CREATE TYPE` and `ALTER TYPE` write it, with its `COLLATE`.
    pub fn type_clause(&self) -> String {
        match &self.collation {
            Some(c) => format!("{} COLLATE {c}", self.type_name),
            None => self.type_name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    /// `format_type(atttypid, atttypmod)`.
    pub type_name: String,
    /// The user-defined type the column uses (the element type for an array), from `pg_type`;
    /// `None` for types in system schemas. A table's row type has the table's name.
    pub type_ref: Option<QualName>,
    pub not_null: bool,
    /// The name of the column's `NOT NULL` constraint when it is not the one the server gives by itself
    /// ([`default_not_null_name`]): one that was written, or that was there before the table or column
    /// was renamed. `None` for a name that is a partition's parent's too, and when the server does not
    /// name them ([`Model::names_not_null`]). Absent from older JSON, and left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_null_name: Option<String>,
    /// `pg_get_expr(adbin, adrelid)`.
    pub default: Option<String>,
    /// `col_description` of the column.
    pub comment: Option<String>,
    /// The sequences the default takes values from (`nextval('<sequence>'::regclass)` in
    /// [`Column::default`], resolved by the server), so the planner can order the default
    /// against them. Empty without a default.
    pub default_sequences: Vec<QualName>,
    /// The functions the default calls, from `pg_attrdef`'s `pg_depend`, by signature, so the
    /// planner can order the default after their creation and before their drop. Derived from
    /// [`Column::default`]; not compared by the diff or the fingerprint. Absent from older JSON,
    /// and left out of it when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_functions: Vec<RoutineId>,
    /// `GENERATED ... AS IDENTITY` (`attidentity`), with its sequence's options.
    pub identity: Option<Identity>,
    /// `COLLATE`: the column's collation when it differs from its type's (`attcollation`).
    /// Absent from older JSON, and left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collation: Option<QualName>,
    /// `GENERATED ALWAYS AS (...) STORED | VIRTUAL` (`attgenerated`). Absent from older JSON, and
    /// left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<GeneratedColumn>,
    /// The column's storage mode (`attstorage`) when it differs from its type's default
    /// (`pg_type.typstorage`); the default is left out to avoid noise on every column. Absent from
    /// older JSON, and left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<ColumnStorage>,
    /// The column's compression method (`attcompression`) when not the server default. Absent from
    /// older JSON, and left out of it when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<ColumnCompression>,
}

/// The name Postgres 18 gives the `NOT NULL` constraint of `column` of `table` when none is written and
/// no other constraint in the schema has it: `<table>_<column>_not_null`, the longer of the two cut
/// until the whole fits in 63 bytes.
pub fn default_not_null_name(table: &str, column: &str) -> String {
    not_null_name(table, column, "_not_null")
}

/// The name Postgres 18 tries `n`th when others have [`default_not_null_name`]: `<table>_<column>_not_null<n>`.
pub fn numbered_not_null_name(table: &str, column: &str, n: usize) -> String {
    not_null_name(table, column, &format!("_not_null{n}"))
}

fn not_null_name(table: &str, column: &str, suffix: &str) -> String {
    let room = 63 - suffix.len() - "_".len();
    let (mut t, mut c) = (table.len(), column.len());
    while t + c > room {
        if t > c { t -= 1 } else { c -= 1 }
    }
    // Never in the middle of a character.
    format!("{}_{}{suffix}", &table[..table.floor_char_boundary(t)], &column[..column.floor_char_boundary(c)])
}

/// A generated column's expression and kind (`pg_attribute.attgenerated`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedColumn {
    /// `pg_get_expr(adbin, adrelid)`.
    pub expression: String,
    pub kind: GeneratedKind,
}

/// How a generated column is computed (`pg_attribute.attgenerated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GeneratedKind {
    /// `GENERATED ALWAYS AS (...) STORED` (`s`).
    Stored,
    /// `GENERATED ALWAYS AS (...) VIRTUAL` (`v`, Postgres 18).
    Virtual,
}

/// A column's storage mode (`pg_attribute.attstorage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    /// `PLAIN` (`p`).
    Plain,
    /// `EXTERNAL` (`e`).
    External,
    /// `EXTENDED` (`x`).
    Extended,
    /// `MAIN` (`m`).
    Main,
}

impl StorageMode {
    /// The SQL keyword of the mode (`PLAIN`, `EXTERNAL`, `EXTENDED`, `MAIN`).
    pub fn as_sql(self) -> &'static str {
        match self {
            StorageMode::Plain => "PLAIN",
            StorageMode::External => "EXTERNAL",
            StorageMode::Extended => "EXTENDED",
            StorageMode::Main => "MAIN",
        }
    }

    /// Parse the catalog char (`p`, `e`, `x`, `m`).
    pub fn from_catalog(c: char) -> Option<StorageMode> {
        match c {
            'p' => Some(StorageMode::Plain),
            'e' => Some(StorageMode::External),
            'x' => Some(StorageMode::Extended),
            'm' => Some(StorageMode::Main),
            _ => None,
        }
    }
}

/// A column's explicit storage mode and its type's default storage (`pg_type.typstorage`), which
/// is what Postgres 15 needs to reset an explicit storage mode (`SET STORAGE DEFAULT` is
/// Postgres 16 and later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnStorage {
    pub mode: StorageMode,
    pub type_default: StorageMode,
}

/// A column's compression method (`pg_attribute.attcompression`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnCompression {
    /// `pglz` (`p`).
    Pglz,
    /// `lz4` (`l`).
    Lz4,
}

impl ColumnCompression {
    /// The method as `SET COMPRESSION` writes it (`pglz`, `lz4`).
    pub fn as_sql(self) -> &'static str {
        match self {
            ColumnCompression::Pglz => "pglz",
            ColumnCompression::Lz4 => "lz4",
        }
    }

    /// Parse the catalog char (`p` or `l`).
    pub fn from_catalog(c: char) -> Option<ColumnCompression> {
        match c {
            'p' => Some(ColumnCompression::Pglz),
            'l' => Some(ColumnCompression::Lz4),
            _ => None,
        }
    }
}

/// How an identity column takes values (`pg_attribute.attidentity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Generated {
    /// `GENERATED ALWAYS` (`a`).
    Always,
    /// `GENERATED BY DEFAULT` (`d`).
    ByDefault,
}

/// An identity column: how it is generated and the options of its implicit sequence, whose type
/// is always the column's type.
///
/// Equality ignores [`Identity::sequence`]: the name is whatever Postgres picked when the
/// identity was added (truncated, or with a digit appended when the name was taken), not part of
/// the desired state.
#[derive(Debug, Clone, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub generated: Generated,
    pub options: SequenceOptions,
    /// The implicit sequence's name, from the catalog (`pg_depend`, `deptype = 'i'`); `None` when
    /// unknown (see [`Identity::sequence_name`]). Only used to order plan steps.
    pub sequence: Option<QualName>,
}

impl PartialEq for Identity {
    fn eq(&self, other: &Identity) -> bool {
        self.generated == other.generated && self.options == other.options
    }
}

impl Identity {
    /// The implicit sequence's name: [`Identity::sequence`], or else the name Postgres gives it
    /// when that name is free and short enough (`<table>_<column>_seq`).
    pub fn sequence_name(&self, table: &QualName, column: &str) -> QualName {
        self.sequence.clone().unwrap_or_else(|| QualName::new(table.schema.clone(), format!("{}_{column}_seq", table.name)))
    }
}

/// A standalone sequence (`pg_class.relkind = 'S'` that is not an identity column's).
///
/// A `serial` column is an integer column whose default is `nextval('<table>_<column>_seq')`
/// and whose sequence is `OWNED BY` it: the model keeps both halves as Postgres stores them (the
/// column's [`Column::default`] and this sequence with [`Sequence::owned_by`]), so a `serial`
/// column compares equal to the same column read back from any database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sequence {
    pub name: QualName,
    /// `format_type(seqtypid, NULL)`: `smallint`, `integer` or `bigint`.
    pub data_type: String,
    pub options: SequenceOptions,
    /// `OWNED BY`: the column whose drop drops the sequence (`pg_depend`, `deptype = 'a'`). The
    /// table is always in the sequence's schema.
    pub owned_by: Option<OwnedBy>,
    /// `obj_description` of the sequence.
    pub comment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedBy {
    pub table: QualName,
    pub column: String,
}

/// A sequence's options as `pg_sequence` reports them (`seqstart`, `seqincrement`, `seqmin`,
/// `seqmax`, `seqcache`, `seqcycle`). The current value is state, not schema, and is not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceOptions {
    pub start: i64,
    pub increment: i64,
    pub min: i64,
    pub max: i64,
    pub cache: i64,
    pub cycle: bool,
}

impl SequenceOptions {
    /// The options Postgres gives a sequence of `data_type` created with `increment` and nothing
    /// else, or `None` for a type that is not `smallint`, `integer` or `bigint`.
    pub fn defaults(data_type: &str, increment: i64) -> Option<SequenceOptions> {
        let (type_min, type_max) = integer_bounds(data_type)?;
        let (min, max) = if increment > 0 { (1, type_max) } else { (type_min, -1) };
        let start = if increment > 0 { min } else { max };
        Some(SequenceOptions { start, increment, min, max, cache: 1, cycle: false })
    }
}

/// The range of a sequence data type as `format_type` prints it.
pub fn integer_bounds(data_type: &str) -> Option<(i64, i64)> {
    match data_type {
        "smallint" => Some((i16::MIN.into(), i16::MAX.into())),
        "integer" => Some((i32::MIN.into(), i32::MAX.into())),
        "bigint" => Some((i64::MIN, i64::MAX)),
        _ => None,
    }
}

/// Quote a string as a SQL literal that reads back the same whatever the target's
/// `standard_conforming_strings` is: a plain `'...'` (quotes doubled) when the text has no
/// backslash, otherwise an escape string `E'...'` with backslashes and quotes doubled.
pub fn quote_literal(text: &str) -> String {
    let escape = text.contains('\\');
    let mut out = String::with_capacity(text.len() + 3);
    if escape {
        out.push('E');
    }
    out.push('\'');
    for c in text.chars() {
        if c == '\'' || (escape && c == '\\') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// Quote an identifier the way Postgres' `quote_ident` does.
pub fn quote_ident(ident: &str) -> String {
    let plain = ident.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && ident.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$')
        && !is_keyword(ident);
    if plain { ident.to_owned() } else { format!("\"{}\"", ident.replace('"', "\"\"")) }
}

/// Keywords `quote_ident` quotes: every Postgres keyword except the unreserved ones.
fn is_keyword(word: &str) -> bool {
    QUOTED_KEYWORDS.binary_search(&word).is_ok()
}

// Reserved, type-function-name and column-name keywords (PostgreSQL 18, src/include/parser/kwlist.h).
const QUOTED_KEYWORDS: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "authorization",
    "between",
    "bigint",
    "binary",
    "bit",
    "boolean",
    "both",
    "case",
    "cast",
    "char",
    "character",
    "check",
    "coalesce",
    "collate",
    "collation",
    "column",
    "concurrently",
    "constraint",
    "create",
    "cross",
    "current_catalog",
    "current_date",
    "current_role",
    "current_schema",
    "current_time",
    "current_timestamp",
    "current_user",
    "dec",
    "decimal",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "exists",
    "extract",
    "false",
    "fetch",
    "float",
    "for",
    "foreign",
    "freeze",
    "from",
    "full",
    "grant",
    "greatest",
    "group",
    "grouping",
    "having",
    "ilike",
    "in",
    "initially",
    "inner",
    "inout",
    "int",
    "integer",
    "intersect",
    "interval",
    "into",
    "is",
    "isnull",
    "join",
    "json",
    "json_array",
    "json_arrayagg",
    "json_exists",
    "json_object",
    "json_objectagg",
    "json_query",
    "json_scalar",
    "json_serialize",
    "json_table",
    "json_value",
    "lateral",
    "leading",
    "least",
    "left",
    "like",
    "limit",
    "localtime",
    "localtimestamp",
    "merge_action",
    "national",
    "natural",
    "nchar",
    "none",
    "normalize",
    "not",
    "notnull",
    "null",
    "nullif",
    "numeric",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "out",
    "outer",
    "overlaps",
    "overlay",
    "placing",
    "position",
    "precision",
    "primary",
    "real",
    "references",
    "returning",
    "right",
    "row",
    "select",
    "session_user",
    "setof",
    "similar",
    "smallint",
    "some",
    "substring",
    "symmetric",
    "system_user",
    "table",
    "tablesample",
    "then",
    "time",
    "timestamp",
    "to",
    "trailing",
    "treat",
    "trim",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "values",
    "varchar",
    "variadic",
    "verbose",
    "when",
    "where",
    "window",
    "with",
    "xmlattributes",
    "xmlconcat",
    "xmlelement",
    "xmlexists",
    "xmlforest",
    "xmlnamespaces",
    "xmlparse",
    "xmlpi",
    "xmlroot",
    "xmlserialize",
    "xmltable",
];

/// An object a [`Model`] map holds, keyed by its own name.
trait Keyed {
    type Key: Ord;
    fn key(&self) -> Self::Key;
}

impl Keyed for Schema {
    type Key = String;
    fn key(&self) -> String {
        self.name.clone()
    }
}

macro_rules! keyed_by_qualname {
    ($($t:ty),*) => {$(
        impl Keyed for $t {
            type Key = QualName;
            fn key(&self) -> QualName {
                self.name.clone()
            }
        }
    )*};
}
keyed_by_qualname!(Table, Enum, Sequence, Domain, Composite, View, MaterializedView);

impl Keyed for Routine {
    type Key = RoutineId;
    fn key(&self) -> RoutineId {
        self.id()
    }
}

impl Keyed for Extension {
    type Key = String;
    fn key(&self) -> String {
        self.name.clone()
    }
}

/// A `BTreeMap` of [`Keyed`] objects as a list of them in key order; a list naming one object twice
/// is refused.
mod as_list {
    use std::collections::BTreeMap;

    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Keyed;

    pub fn serialize<V: Keyed + Serialize, S: Serializer>(map: &BTreeMap<V::Key, V>, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(map.values())
    }

    pub fn deserialize<'de, V, D>(d: D) -> Result<BTreeMap<V::Key, V>, D::Error>
    where
        V: Keyed + Deserialize<'de>,
        D: Deserializer<'de>,
    {
        let mut map = BTreeMap::new();
        for v in Vec::<V>::deserialize(d)? {
            if map.insert(v.key(), v).is_some() {
                return Err(D::Error::custom("an object is listed twice"));
            }
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_not_null_constraint_is_named_as_postgres_names_it() {
        assert_eq!(default_not_null_name("t", "id"), "t_id_not_null");
        // Read from Postgres 18.
        assert_eq!(
            default_not_null_name("a234567890123456789012345678901234567890", "b234567890123456789012345678901234567890"),
            "a23456789012345678901234567_b2345678901234567890123456_not_null"
        );
        assert_eq!(
            default_not_null_name("u", "é234567890123456789012345678901234567890é"),
            "u_é234567890123456789012345678901234567890é_not_null"
        );
        // A character is not cut in two.
        let cut = default_not_null_name("t", &"é".repeat(40));
        assert_eq!(cut, format!("t_{}_not_null", "é".repeat(26)));
    }

    #[test]
    fn keywords_sorted() {
        assert!(QUOTED_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn literal_quoting() {
        assert_eq!(quote_literal("plain"), "'plain'");
        assert_eq!(quote_literal(""), "''");
        assert_eq!(quote_literal("it's"), "'it''s'");
        assert_eq!(quote_literal("''"), "''''''");
        assert_eq!(quote_literal("a\\b"), "E'a\\\\b'");
        assert_eq!(quote_literal("a\\'b"), "E'a\\\\''b'");
        assert_eq!(quote_literal("\\"), "E'\\\\'");
        assert_eq!(quote_literal("tab\\\nnew"), "E'tab\\\\\nnew'");
        assert_eq!(quote_literal("caf\u{e9} \u{1F600}"), "'caf\u{e9} \u{1F600}'");
        assert_eq!(quote_literal("caf\u{e9}\\"), "E'caf\u{e9}\\\\'");
        assert_eq!(quote_literal("line1\nline2"), "'line1\nline2'");
    }

    #[test]
    fn sequence_defaults_follow_the_type_and_direction() {
        let up = SequenceOptions::defaults("integer", 1).expect("integer");
        assert_eq!(up, SequenceOptions { start: 1, increment: 1, min: 1, max: 2147483647, cache: 1, cycle: false });
        let down = SequenceOptions::defaults("smallint", -2).expect("smallint");
        assert_eq!(down, SequenceOptions { start: -1, increment: -2, min: -32768, max: -1, cache: 1, cycle: false });
        assert_eq!(SequenceOptions::defaults("bigint", 1).map(|o| o.max), Some(i64::MAX));
        assert_eq!(SequenceOptions::defaults("numeric", 1), None);
    }

    #[test]
    fn deferrability_is_stripped_from_the_printed_definition() {
        let fk = |definition: &str, deferrable, deferred| Constraint {
            name: "fk".into(),
            kind: ConstraintKind::ForeignKey,
            definition: definition.into(),
            deferrable,
            deferred,
            validated: true,
            columns: vec![],
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let base = "FOREIGN KEY (a) REFERENCES p(id) ON DELETE CASCADE";
        assert_eq!(fk(base, false, false).definition_without_deferrability(), base);
        assert_eq!(fk(&format!("{base} DEFERRABLE"), true, false).definition_without_deferrability(), base);
        assert_eq!(fk(&format!("{base} DEFERRABLE INITIALLY DEFERRED"), true, true).definition_without_deferrability(), base);
        assert_eq!(
            fk(&format!("{base} DEFERRABLE INITIALLY DEFERRED NOT VALID"), true, true).definition_without_deferrability(),
            format!("{base} NOT VALID")
        );
        // Only what the flags say the server printed is removed.
        assert_eq!(fk(&format!("{base} DEFERRABLE"), false, false).definition_without_deferrability(), format!("{base} DEFERRABLE"));
    }

    #[test]
    fn empty_database_has_the_public_comment() {
        let m = Model::empty_database();
        assert_eq!(m.schemas["public"].comment.as_deref(), Some("standard public schema"));
    }

    #[test]
    fn quoting() {
        assert_eq!(quote_ident("users"), "users");
        assert_eq!(quote_ident("_a1$"), "_a1$");
        assert_eq!(quote_ident("Users"), "\"Users\"");
        assert_eq!(quote_ident("user"), "\"user\"");
        assert_eq!(quote_ident("1a"), "\"1a\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident("name"), "name");
    }

    /// A model with one of everything: schemas, tables with columns of every shape, constraints,
    /// enums, sequences and comments.
    fn sample() -> Model {
        let t = QualName::new("app", "users");
        let ints = SequenceOptions::defaults("integer", 1).expect("integer");
        let mut m = Model::empty_database();
        m.schemas.insert("app".into(), Schema { name: "app".into(), comment: None });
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
            functions: Vec::new(),
        };
        let fk = Constraint {
            name: "users_team_fkey".into(),
            kind: ConstraintKind::ForeignKey,
            definition: "FOREIGN KEY (team) REFERENCES app.teams(id) DEFERRABLE".into(),
            deferrable: true,
            deferred: false,
            validated: false,
            columns: vec!["team".into()],
            references: Some(References {
                table: QualName::new("app", "teams"),
                columns: vec!["id".into()],
                constraint: Some("teams_pkey".into()),
            }),
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let column = |name: &str, type_name: &str| Column {
            name: name.into(),
            type_name: type_name.into(),
            type_ref: None,
            not_null: false,
            not_null_name: None,
            default: None,
            comment: None,
            default_sequences: vec![],
            default_functions: Vec::new(),
            identity: None,

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        };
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
                not_null: true,
                ..column("n", "integer")
            },
            Column { type_ref: Some(QualName::new("app", "mood")), comment: Some("how they feel".into()), ..column("mood", "app.mood[]") },
            column("team", "integer"),
        ];
        let index = Index {
            name: "users_lower_idx".into(),
            definition: "CREATE INDEX users_lower_idx ON app.users USING btree (lower((mood)::text)) WHERE (team > 0)".into(),
            unique: false,
            columns: vec!["mood".into(), "team".into()],
            comment: Some("lookups".into()),
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        m.tables.insert(
            t.clone(),
            Table {
                name: t.clone(),
                columns,
                comment: Some("people".into()),
                constraints: vec![pk, fk],
                indexes: vec![index],
                partition_key: None,
                partition_of: None,
                inherited: Default::default(),

                reloptions: Vec::new(),
                replica_identity: Default::default(),
                unlogged: false,
                kept_not_null: Default::default(),
                children: Default::default(),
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
                options: SequenceOptions { cycle: true, ..ints },
                owned_by: Some(OwnedBy { table: t, column: "n".into() }),
                comment: Some("counter".into()),
            },
        );
        let code = QualName::new("app", "code");
        m.domains.insert(
            code.clone(),
            Domain {
                name: code.clone(),
                base_type: "app.mood".into(),
                base_ref: Some(QualName::new("app", "mood")),
                collation: Some(QualName::new("pg_catalog", "C")),
                default: Some("'ok'::app.mood".into()),
                default_functions: Vec::new(),
                not_null: true,
                constraints: vec![DomainConstraint {
                    name: "code_check".into(),
                    definition: "CHECK ((VALUE <> 'sad'::app.mood)) NOT VALID".into(),
                    validated: false,
                    comment: Some("never sad".into()),
                    functions: Vec::new(),
                }],
                comment: Some("a code".into()),
            },
        );
        let pair = QualName::new("app", "pair");
        let attributes = vec![
            Attribute {
                name: "a".into(),
                type_name: "app.code[]".into(),
                type_ref: Some(code),
                collation: None,
                comment: Some("first".into()),
            },
            Attribute {
                name: "b".into(),
                type_name: "text".into(),
                type_ref: None,
                collation: Some(QualName::new("pg_catalog", "C")),
                comment: None,
            },
        ];
        m.composites.insert(pair.clone(), Composite { name: pair, attributes, comment: Some("two".into()) });
        m
    }

    #[test]
    fn clauses_print_the_collation() {
        let m = sample();
        let d = &m.domains[&QualName::new("app", "code")];
        assert_eq!(d.base_type_clause(), "app.mood COLLATE pg_catalog.\"C\"");
        assert_eq!(d.constraints[0].body(), "CHECK ((VALUE <> 'sad'::app.mood))");
        let p = &m.composites[&QualName::new("app", "pair")];
        assert_eq!(p.attribute("a").map(Attribute::type_clause).as_deref(), Some("app.code[]"));
        assert_eq!(p.attribute("b").map(Attribute::type_clause).as_deref(), Some("text COLLATE pg_catalog.\"C\""));
    }

    #[test]
    fn model_round_trips_through_json() {
        let m = sample();
        let json = serde_json::to_string(&m).expect("serialize");
        let back: Model = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, m);
        // `Identity` equality ignores the sequence name; the JSON does not.
        assert_eq!(serde_json::to_string(&back).expect("serialize"), json);
    }

    #[test]
    fn json_without_indexes_reads_as_none() {
        let s = r#"{"schemas":[],"tables":[{"name":{"schema":"public","name":"t"},"columns":[],"comment":null,"constraints":[]}],"enums":[],"sequences":[]}"#;
        let m: Model = serde_json::from_str(s).expect("deserialize");
        assert!(m.tables[&QualName::new("public", "t")].indexes.is_empty());
        assert!(m.domains.is_empty() && m.composites.is_empty());
    }

    #[test]
    fn model_lists_refuse_duplicates() {
        let s = r#"{"schemas":[{"name":"a","comment":null},{"name":"a","comment":null}],"tables":[],"enums":[],"sequences":[]}"#;
        let err = serde_json::from_str::<Model>(s).expect_err("duplicate schema");
        assert!(err.to_string().contains("listed twice"), "{err}");
    }

    /// The JSON of a model is part of pgmig's interface: a change here must be deliberate.
    #[test]
    fn model_json_is_pinned() {
        let t = QualName::new("public", "t");
        let mut m = Model::empty_database();
        let id = Column {
            name: "id".into(),
            type_name: "bigint".into(),
            type_ref: None,
            not_null: true,
            not_null_name: None,
            default: None,
            comment: None,
            default_sequences: vec![],
            default_functions: Vec::new(),
            identity: Some(Identity {
                generated: Generated::Always,
                options: SequenceOptions::defaults("bigint", 1).expect("bigint"),
                sequence: None,
            }),

            collation: None,
            compression: None,
            generated: None,

            storage: None,
        };
        let check = Constraint {
            name: "t_id_check".into(),
            kind: ConstraintKind::Check,
            definition: "CHECK ((id > 0))".into(),
            deferrable: false,
            deferred: false,
            validated: true,
            columns: vec!["id".into()],
            references: None,
            comment: None,
            index_definition: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        let index = Index {
            name: "t_id_idx".into(),
            definition: "CREATE UNIQUE INDEX t_id_idx ON public.t USING btree (id) NULLS NOT DISTINCT".into(),
            unique: true,
            columns: vec!["id".into()],
            comment: None,
            on_partitioned_table: false,
            functions: Vec::new(),
        };
        m.tables.insert(
            t.clone(),
            Table {
                name: t,
                columns: vec![id],
                comment: None,
                constraints: vec![check],
                indexes: vec![index],
                partition_key: None,
                partition_of: None,
                inherited: Default::default(),

                reloptions: Vec::new(),
                replica_identity: Default::default(),
                unlogged: false,
                kept_not_null: Default::default(),
                children: Default::default(),
            },
        );
        let want = r#"{
  "schemas": [
    {
      "name": "public",
      "comment": "standard public schema"
    }
  ],
  "tables": [
    {
      "name": {
        "schema": "public",
        "name": "t"
      },
      "columns": [
        {
          "name": "id",
          "type_name": "bigint",
          "type_ref": null,
          "not_null": true,
          "default": null,
          "comment": null,
          "default_sequences": [],
          "identity": {
            "generated": "always",
            "options": {
              "start": 1,
              "increment": 1,
              "min": 1,
              "max": 9223372036854775807,
              "cache": 1,
              "cycle": false
            },
            "sequence": null
          }
        }
      ],
      "comment": null,
      "constraints": [
        {
          "name": "t_id_check",
          "kind": "check",
          "definition": "CHECK ((id > 0))",
          "deferrable": false,
          "deferred": false,
          "validated": true,
          "columns": [
            "id"
          ],
          "references": null,
          "comment": null
        }
      ],
      "indexes": [
        {
          "name": "t_id_idx",
          "definition": "CREATE UNIQUE INDEX t_id_idx ON public.t USING btree (id) NULLS NOT DISTINCT",
          "unique": true,
          "columns": [
            "id"
          ],
          "comment": null
        }
      ]
    }
  ],
  "enums": [],
  "sequences": [],
  "domains": [],
  "composites": [],
  "extensions": []
}"#;
        assert_eq!(serde_json::to_string_pretty(&m).expect("serialize"), want);
    }
    #[test]
    fn table_and_column_attributes_round_trip_through_json() {
        let mut m = sample();
        let t = QualName::new("app", "users");
        {
            let table = m.tables.get_mut(&t).expect("users");
            table.unlogged = true;
            table.reloptions = vec!["autovacuum_enabled=false".into(), "fillfactor=70".into()];
            table.replica_identity = ReplicaIdentity::Index("users_lower_idx".into());
            let team = table.columns.iter_mut().find(|c| c.name == "team").expect("team");
            team.collation = Some(QualName::new("pg_catalog", "C"));
            team.generated = Some(GeneratedColumn { expression: "(id + 1)".into(), kind: GeneratedKind::Stored });
            team.storage = Some(ColumnStorage { mode: StorageMode::External, type_default: StorageMode::Plain });
            team.compression = Some(ColumnCompression::Lz4);
        }
        let json = serde_json::to_string(&m).expect("serialize");
        let back: Model = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, m);
        for needle in [
            r#""unlogged":true"#,
            r#""reloptions":["autovacuum_enabled=false","fillfactor=70"]"#,
            r#""replica_identity":{"index":"users_lower_idx"}"#,
            r#""collation":{"schema":"pg_catalog","name":"C"}"#,
            r#""generated":{"expression":"(id + 1)","kind":"stored"}"#,
            r#""storage":{"mode":"external","type_default":"plain"}"#,
            r#""compression":"lz4""#,
        ] {
            assert!(json.contains(needle), "missing {needle} in {json}");
        }
    }

    #[test]
    fn views_and_matviews_round_trip_through_json() {
        let mut m = Model::empty_database();
        let vname = QualName::new("public", "v");
        let column = ViewColumn { name: "id".into(), type_name: "integer".into(), type_ref: None };
        m.views.insert(
            vname.clone(),
            View {
                name: vname.clone(),
                definition: " SELECT 1 AS id;".into(),
                columns: vec![column.clone()],
                comment: Some("a view".into()),
                options: ViewOptions { security_barrier: true, security_invoker: true, check_option: Some(CheckOption::Cascaded) },
                dependencies: vec![Dependency { name: QualName::new("public", "t"), columns: vec!["id".into()] }],
                routine_dependencies: vec![RoutineId::new(QualName::new("public", "fn"), vec!["integer".into()])],
            },
        );
        let mvname = QualName::new("public", "mv");
        m.materialized_views.insert(
            mvname.clone(),
            MaterializedView {
                name: mvname,
                definition: " SELECT 1 AS id;".into(),
                columns: vec![column],
                comment: Some("a matview".into()),
                populated: false,
                reloptions: vec!["fillfactor=70".into()],
                indexes: vec![Index {
                    name: "mv_id_idx".into(),
                    definition: "CREATE INDEX mv_id_idx ON public.mv USING btree (id)".into(),
                    unique: false,
                    columns: vec!["id".into()],
                    comment: None,
                    on_partitioned_table: false,
                    functions: Vec::new(),
                }],
                dependencies: vec![],
                routine_dependencies: Vec::new(),
            },
        );
        let json = serde_json::to_string(&m).expect("serialize");
        assert!(json.contains(r#""views":[{"name""#) && json.contains(r#""materialized_views":[{"name""#), "{json}");
        assert!(json.contains(r#""options":{"security_barrier":true,"security_invoker":true,"check_option":"cascaded"}"#), "{json}");
        assert!(json.contains(r#""routine_dependencies":[{"name":{"schema":"public","name":"fn"},"args":["integer"]}]"#), "{json}");
        let back: Model = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, m);
        // A model without views or materialized views serializes without the new fields, and
        // older JSON without them parses.
        let plain = serde_json::to_string(&Model::empty_database()).expect("serialize");
        assert!(!plain.contains("views"), "{plain}");
        let old: Model = serde_json::from_str(r#"{"schemas":[],"tables":[],"enums":[],"sequences":[]}"#).expect("old");
        assert!(old.views.is_empty() && old.materialized_views.is_empty());
    }

    #[test]
    fn functions_and_procedures_round_trip_through_json() {
        let args = vec![RoutineArg { mode: ArgMode::In, name: Some("a".into()), type_name: "integer".into(), type_ref: None }];
        let function = Routine {
            name: QualName::new("public", "f"),
            args: args.clone(),
            result: Some("integer".into()),
            result_ref: None,
            language: "sql".into(),
            volatility: Volatility::Immutable,
            strict: true,
            security_definer: false,
            leakproof: false,
            parallel_safety: ParallelSafety::Safe,
            cost: "5".into(),
            rows: "0".into(),
            config: vec!["search_path=public".into()],
            body: "SELECT a".into(),
            sql_body: false,
            comment: Some("a function".into()),
            dependencies: vec![Dependency { name: QualName::new("public", "t"), columns: vec![] }],
            routine_dependencies: vec![],
        };
        let overload = Routine {
            name: QualName::new("public", "f"),
            args: vec![RoutineArg { name: Some("b".into()), type_name: "text".into(), ..args[0].clone() }],
            result: Some("text".into()),
            body: "SELECT b".into(),
            comment: None,
            ..function.clone()
        };
        let procedure = Routine {
            name: QualName::new("public", "p"),
            args: vec![RoutineArg { mode: ArgMode::InOut, name: Some("a".into()), type_name: "integer".into(), type_ref: None }],
            result: None,
            result_ref: None,
            language: "sql".into(),
            volatility: Volatility::Volatile,
            strict: false,
            security_definer: true,
            leakproof: false,
            parallel_safety: ParallelSafety::Unsafe,
            cost: "100".into(),
            rows: "0".into(),
            config: vec![],
            body: "BEGIN ATOMIC\n SELECT 1;\nEND".into(),
            sql_body: true,
            comment: None,
            dependencies: vec![],
            routine_dependencies: vec![RoutineId::new(QualName::new("public", "fn"), vec!["integer".into()])],
        };
        let mut m = Model::empty_database();
        m.functions.insert(function.clone().id(), function.clone());
        m.functions.insert(overload.clone().id(), overload);
        m.procedures.insert(procedure.clone().id(), procedure);
        let json = serde_json::to_string(&m).expect("serialize");
        assert!(json.contains(r#""functions":[{"name""#) && json.contains(r#""procedures":[{"name""#), "{json}");
        assert!(json.contains(r#""volatility":"immutable""#) && json.contains(r#""parallel_safety":"safe""#), "{json}");
        assert!(json.contains(r#""mode":"in_out""#), "{json}");
        assert!(json.contains(r#""sql_body":true"#), "{json}");
        // A string body leaves `sql_body` out (serde default false).
        assert_eq!(json.matches(r#""sql_body""#).count(), 1, "{json}");
        let back: Model = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, m);
        assert_eq!(back.functions.len(), 2, "overloads are distinct");
        // A model without routines serializes without the fields, and older JSON parses.
        let plain = serde_json::to_string(&Model::empty_database()).expect("serialize");
        assert!(!plain.contains("functions") && !plain.contains("procedures"), "{plain}");
        let old: Model = serde_json::from_str(r#"{"schemas":[],"tables":[],"enums":[],"sequences":[]}"#).expect("old");
        assert!(old.functions.is_empty() && old.procedures.is_empty());
        // Two routines with the same signature are refused.
        let mut dup = Model::empty_database();
        dup.functions.insert(function.id(), function.clone());
        let one = serde_json::to_value(&dup).expect("serialize");
        let list = one["functions"].as_array().expect("functions list");
        let doubled = serde_json::json!({
            "schemas": [],
            "tables": [],
            "enums": [],
            "sequences": [],
            "functions": [list[0], list[0]],
        });
        let err = serde_json::from_value::<Model>(doubled).expect_err("duplicate signature");
        assert!(err.to_string().contains("listed twice"), "{err}");
    }

    #[test]
    fn view_columns_can_be_replaced_only_when_kept_and_appended() {
        let col = |name: &str, ty: &str| ViewColumn { name: name.into(), type_name: ty.into(), type_ref: None };
        let old = vec![col("id", "integer"), col("name", "text")];
        let appended = vec![col("id", "integer"), col("name", "text"), col("n", "bigint")];
        let renamed = vec![col("id", "integer"), col("title", "text")];
        let retyped = vec![col("id", "integer"), col("name", "varchar")];
        let dropped = vec![col("id", "integer")];
        assert!(ViewColumn::replaceable(&old, &old));
        assert!(ViewColumn::replaceable(&old, &appended));
        assert!(!ViewColumn::replaceable(&old, &renamed));
        assert!(!ViewColumn::replaceable(&old, &retyped));
        assert!(!ViewColumn::replaceable(&old, &dropped));
        assert_eq!(
            ViewOptions { security_barrier: true, check_option: Some(CheckOption::Local), ..Default::default() }.entries(),
            ["security_barrier=true", "check_option=local"]
        );
    }
}
