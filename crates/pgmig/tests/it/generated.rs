//! Generated schema pairs: a seeded generator of a schema (`from`) and a copy of it with random edits
//! (`to`). For each pair: load `from` into a target and `to` into a shadow, diff, plan, apply the plan
//! to the target as the corpus does, inspect it again, and diff once more. Nothing may be left to
//! change, and the target must have `to`'s fingerprint. See `docs/GENERATED_PAIRS.md`.
//!
//! The pairs run as `SHARDS` tests (`generated::shard_N`, pair `i` in shard `i % SHARDS`).
//! `PGMIG_GEN_SEED` and `PGMIG_GEN_COUNT` choose the pairs (pair `i` has seed `PGMIG_GEN_SEED + i`, so
//! `PGMIG_GEN_SEED=<seed> PGMIG_GEN_COUNT=1` replays one); without them CI's fixed seed runs.
//! A failing pair is shrunk for up to `PGMIG_GEN_SHRINK_SECS` seconds.
//!
//! A failure that is an open bug listed in [`KNOWN`] is counted under its issue, and a plan the planner
//! refuses (`unsupported changes`) is counted as refused: neither fails the run, so it reports new
//! bugs only.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use pgmig::{PlanOptions, diff, diff_with_casts, fingerprint, inspect, plan_with};

use crate::support::{TestDb, backend_name, postgres_dsn, shadow};

/// CI's fixed seed (the issue that asked for the generator).
const DEFAULT_SEED: u64 = 226_000;
/// Pairs CI runs on pgmem: each costs about 2 s in the unoptimized test build.
const DEFAULT_COUNT_PGMEM: u64 = 48;
/// Pairs CI runs on each Postgres version.
const DEFAULT_COUNT_POSTGRES: u64 = 48;
const DEFAULT_SHRINK_SECS: u64 = 60;

// ---------------------------------------------------------------------------------------------
// Random numbers: SplitMix64, so a seed means the same pair on every platform and Rust version.

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        let mut r = Rng(seed);
        r.next();
        r
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`; `n` must not be 0.
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n).unwrap_or(u64::MAX)).unwrap_or(0)
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn small(&mut self) -> u8 {
        u8::try_from(self.next() % 8).unwrap_or(0)
    }

    fn pick<T: Clone>(&mut self, xs: &[T]) -> Option<T> {
        if xs.is_empty() { None } else { Some(xs[self.below(xs.len())].clone()) }
    }
}

// ---------------------------------------------------------------------------------------------
// The abstract schema. Objects are keyed by a name unique across the pair; references (a column's
// type, a foreign key's table, an index's columns) are resolved when the schema is rendered, and a
// reference to something missing drops the feature that holds it. So every edit and every shrink
// step renders to SQL that loads, without tracking dependencies here.

#[derive(Clone, Debug, PartialEq)]
enum Ty {
    Int2,
    Int4,
    Int8,
    Numeric(u8, u8),
    Text,
    Varchar(u8),
    Bool,
    Date,
    Timestamptz,
    /// An enum, domain or composite type of the schema, by key; `text` when it is missing.
    User(String),
}

const BUILTIN: [Ty; 10] =
    [Ty::Int2, Ty::Int4, Ty::Int8, Ty::Numeric(10, 2), Ty::Numeric(5, 0), Ty::Text, Ty::Varchar(20), Ty::Bool, Ty::Date, Ty::Timestamptz];

#[derive(Clone, Debug, PartialEq)]
enum ColDefault {
    Literal(u8),
    /// `nextval` of a sequence, by key.
    Next(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Column {
    name: String,
    ty: Ty,
    not_null: bool,
    default: Option<ColDefault>,
    /// `Some(true)`: `GENERATED ALWAYS AS IDENTITY`; `Some(false)`: `BY DEFAULT`.
    identity: Option<bool>,
    comment: Option<u8>,
}

/// A constraint over columns. `named` false leaves the name to Postgres; `id` names it otherwise and
/// identifies it while shrinking.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    id: String,
    named: bool,
    cols: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Check {
    id: String,
    named: bool,
    col: String,
    variant: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct Fk {
    id: String,
    named: bool,
    col: String,
    table: String,
    on_delete: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PartKind {
    Range,
    List,
}

#[derive(Clone, Debug, PartialEq)]
struct Part {
    name: String,
    /// `None` is the default partition.
    bound: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
struct PartitionBy {
    kind: PartKind,
    key: String,
    parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq)]
struct Table {
    schema: &'static str,
    cols: Vec<Column>,
    pk: Option<Key>,
    uniques: Vec<Key>,
    checks: Vec<Check>,
    fks: Vec<Fk>,
    partition: Option<PartitionBy>,
    comment: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
struct Index {
    table: String,
    cols: Vec<(String, bool)>,
    unique: bool,
    hash: bool,
    /// `lower(first column)` instead of the column, when it is text.
    lower: bool,
    partial: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Sequence {
    schema: &'static str,
    ty: Ty,
    start: u8,
    increment: u8,
    cache: u8,
    cycle: bool,
    owned_by: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
struct Domain {
    schema: &'static str,
    base: Ty,
    not_null: bool,
    default: Option<u8>,
    check: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
struct Function {
    schema: &'static str,
    /// The SQL name: functions may share it (overloads).
    name: String,
    arg: Ty,
    ret: Ty,
    body: u8,
    volatility: u8,
    strict: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct View {
    schema: &'static str,
    table: String,
    cols: Vec<String>,
    filter: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Obj {
    Enum { schema: &'static str, labels: Vec<String> },
    Domain(Domain),
    Composite { schema: &'static str, attrs: Vec<(String, Ty)> },
    Sequence(Sequence),
    Function(Function),
    Table(Table),
    Index(Index),
    View(View),
}

impl Obj {
    fn schema_mut(&mut self) -> Option<&mut &'static str> {
        match self {
            Obj::Enum { schema, .. } | Obj::Composite { schema, .. } => Some(schema),
            Obj::Domain(d) => Some(&mut d.schema),
            Obj::Sequence(s) => Some(&mut s.schema),
            Obj::Function(f) => Some(&mut f.schema),
            Obj::Table(t) => Some(&mut t.schema),
            Obj::View(v) => Some(&mut v.schema),
            Obj::Index(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
struct Schema {
    objs: BTreeMap<String, Obj>,
}

impl Schema {
    fn table(&self, key: &str) -> Option<&Table> {
        match self.objs.get(key) {
            Some(Obj::Table(t)) => Some(t),
            _ => None,
        }
    }

    fn keys_where(&self, f: impl Fn(&Obj) -> bool) -> Vec<String> {
        self.objs.iter().filter(|(_, o)| f(o)).map(|(k, _)| k.clone()).collect()
    }

    fn tables(&self) -> Vec<String> {
        self.keys_where(|o| matches!(o, Obj::Table(_)))
    }
}

// ---------------------------------------------------------------------------------------------
// Rendering.

/// What a type is for literals, checks and keys.
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Int,
    Numeric,
    Text,
    Bool,
    Date,
    Timestamptz,
    Enum(Vec<String>),
    Composite,
    /// A domain over a kind above.
    Domain(Box<Kind>),
}

impl Kind {
    fn base(&self) -> &Kind {
        match self {
            Kind::Domain(k) => k.base(),
            k => k,
        }
    }

    fn indexable(&self) -> bool {
        !matches!(self.base(), Kind::Composite)
    }
}

fn q(schema: &str, name: &str) -> String {
    format!("{schema}.{name}")
}

struct Render<'a> {
    s: &'a Schema,
    out: String,
}

impl Render<'_> {
    fn builtin(ty: &Ty) -> Option<(String, Kind)> {
        Some(match ty {
            Ty::Int2 => ("smallint".into(), Kind::Int),
            Ty::Int4 => ("integer".into(), Kind::Int),
            Ty::Int8 => ("bigint".into(), Kind::Int),
            Ty::Numeric(p, s) => (format!("numeric({p},{s})"), Kind::Numeric),
            Ty::Text => ("text".into(), Kind::Text),
            Ty::Varchar(n) => (format!("varchar({n})"), Kind::Text),
            Ty::Bool => ("boolean".into(), Kind::Bool),
            Ty::Date => ("date".into(), Kind::Date),
            Ty::Timestamptz => ("timestamptz".into(), Kind::Timestamptz),
            Ty::User(_) => return None,
        })
    }

    /// The SQL type and its kind; a missing user type is `text`.
    fn ty(&self, ty: &Ty) -> (String, Kind) {
        if let Some(b) = Self::builtin(ty) {
            return b;
        }
        let Ty::User(key) = ty else { unreachable!() };
        match self.s.objs.get(key) {
            Some(Obj::Enum { schema, labels }) if !labels.is_empty() => (q(schema, key), Kind::Enum(labels.clone())),
            Some(Obj::Domain(d)) => (q(d.schema, key), Kind::Domain(Box::new(self.ty(&d.base).1))),
            Some(Obj::Composite { schema, attrs }) if !self.composite_attrs(attrs).is_empty() => (q(schema, key), Kind::Composite),
            _ => ("text".into(), Kind::Text),
        }
    }

    /// The attributes of a composite type that render: builtin types and enums.
    fn composite_attrs(&self, attrs: &[(String, Ty)]) -> Vec<(String, String)> {
        attrs
            .iter()
            .filter(|(_, ty)| match ty {
                Ty::User(k) => matches!(self.s.objs.get(k), Some(Obj::Enum { labels, .. }) if !labels.is_empty()),
                _ => true,
            })
            .map(|(n, ty)| (n.clone(), self.ty(ty).0))
            .collect()
    }

    fn literal(kind: &Kind, v: u8) -> Option<String> {
        let v = usize::from(v);
        Some(match kind {
            Kind::Int => ["0", "42", "-1", "7"][v % 4].into(),
            Kind::Numeric => ["0", "1.50", "-2"][v % 3].into(),
            Kind::Text => ["''", "'x'", "'it''s'"][v % 3].into(),
            Kind::Bool => ["true", "false"][v % 2].into(),
            Kind::Date => ["CURRENT_DATE", "'2020-01-01'"][v % 2].into(),
            Kind::Timestamptz => ["now()", "'2020-01-01 00:00:00+00'"][v % 2].into(),
            Kind::Enum(labels) => format!("'{}'", labels[v % labels.len()]),
            Kind::Composite => return None,
            Kind::Domain(k) => return Self::literal(k, u8::try_from(v).unwrap_or(0)),
        })
    }

    fn check_expr(col: &str, kind: &Kind, v: u8) -> String {
        let v = usize::from(v);
        match kind {
            Kind::Int => [format!("{col} > 0"), format!("{col} <> 7"), format!("{col} BETWEEN -5 AND 1000")][v % 3].clone(),
            Kind::Numeric => format!("{col} >= 0"),
            Kind::Text => [format!("length({col}) < 50"), format!("{col} <> ''")][v % 2].clone(),
            Kind::Bool => [format!("{col} IS NOT NULL"), col.to_owned()][v % 2].clone(),
            Kind::Date | Kind::Timestamptz => format!("{col} > '2000-01-01'"),
            Kind::Enum(_) | Kind::Composite | Kind::Domain(_) => format!("{col} IS NOT NULL"),
        }
    }

    fn col_kind(&self, t: &Table, col: &str) -> Option<Kind> {
        t.cols.iter().find(|c| c.name == col).map(|c| self.ty(&c.ty).1)
    }

    /// The partition key, when the table is partitioned and its key is a plain integer column.
    fn partition_key<'t>(&self, t: &'t Table) -> Option<&'t PartitionBy> {
        let p = t.partition.as_ref()?;
        let c = t.cols.iter().find(|c| c.name == p.key)?;
        (matches!(c.ty, Ty::Int2 | Ty::Int4 | Ty::Int8)).then_some(p)
    }

    /// A key's columns that exist and can be indexed, deduplicated; on a partitioned table it must
    /// hold the partition key.
    fn key_cols(&self, t: &Table, cols: &[String]) -> Option<Vec<String>> {
        let mut seen = BTreeSet::new();
        let out: Vec<String> =
            cols.iter().filter(|c| self.col_kind(t, c).is_some_and(|k| k.indexable()) && seen.insert((*c).clone())).cloned().collect();
        if out.is_empty() {
            return None;
        }
        if let Some(p) = self.partition_key(t)
            && !out.contains(&p.key)
        {
            return None;
        }
        Some(out)
    }

    /// The single primary-key column of a table, with its SQL type.
    fn single_pk(&self, key: &str) -> Option<(String, String)> {
        let t = self.s.table(key)?;
        let cols = self.key_cols(t, &t.pk.as_ref()?.cols)?;
        let [col] = cols.as_slice() else { return None };
        let ty = self.ty(&t.cols.iter().find(|c| &c.name == col)?.ty).0;
        Some((col.clone(), ty))
    }

    fn line(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }

    fn render(mut self) -> String {
        let s = self.s;
        let uses_app = s.objs.values().any(|o| {
            let mut o = o.clone();
            o.schema_mut().is_some_and(|sch| *sch == "app")
        });
        if uses_app {
            self.line("CREATE SCHEMA app;");
        }
        for (k, o) in &s.objs {
            if let Obj::Enum { schema, labels } = o
                && !labels.is_empty()
            {
                let labels: Vec<String> = labels.iter().map(|l| format!("'{l}'")).collect();
                self.line(&format!("CREATE TYPE {} AS ENUM ({});", q(schema, k), labels.join(", ")));
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Domain(d) = o {
                let (base, kind) = self.ty(&d.base);
                let mut sql = format!("CREATE DOMAIN {} AS {base}", q(d.schema, k));
                if let Some(v) = d.default.and_then(|v| Self::literal(&kind, v)) {
                    let _ = write!(sql, " DEFAULT {v}");
                }
                if d.not_null {
                    sql.push_str(" NOT NULL");
                }
                if let Some(v) = d.check {
                    let _ = write!(sql, " CHECK ({})", Self::check_expr("VALUE", &kind, v));
                }
                self.line(&format!("{sql};"));
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Composite { schema, attrs } = o {
                let attrs = self.composite_attrs(attrs);
                if !attrs.is_empty() {
                    let attrs: Vec<String> = attrs.iter().map(|(n, t)| format!("{n} {t}")).collect();
                    self.line(&format!("CREATE TYPE {} AS ({});", q(schema, k), attrs.join(", ")));
                }
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Sequence(sq) = o {
                let ty = self.ty(&sq.ty).0;
                let cycle = if sq.cycle { " CYCLE" } else { "" };
                self.line(&format!(
                    "CREATE SEQUENCE {} AS {ty} START {} INCREMENT {} CACHE {}{cycle};",
                    q(sq.schema, k),
                    sq.start,
                    sq.increment,
                    sq.cache
                ));
            }
        }
        let mut signatures = BTreeSet::new();
        for o in s.objs.values() {
            if let Obj::Function(f) = o {
                let (arg, ak) = self.ty(&f.arg);
                let (ret, rk) = self.ty(&f.ret);
                if !signatures.insert((f.schema, f.name.clone(), arg.clone())) {
                    continue;
                }
                let n = f.body;
                let body = match (ak.base(), rk.base()) {
                    (Kind::Int, Kind::Int) => format!("SELECT (x + {n})::{ret}"),
                    (Kind::Int, _) => format!("SELECT x::text || '{n}'"),
                    (_, Kind::Int) => format!("SELECT (length(x) + {n})::{ret}"),
                    _ => format!("SELECT x || '{n}'"),
                };
                let vol = ["IMMUTABLE", "STABLE", "VOLATILE"][usize::from(f.volatility % 3)];
                let strict = if f.strict { " STRICT" } else { "" };
                self.line(&format!(
                    "CREATE FUNCTION {}(x {arg}) RETURNS {ret} LANGUAGE sql {vol}{strict} AS $${body}$$;",
                    q(f.schema, &f.name)
                ));
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Table(t) = o {
                self.table(k, t);
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Sequence(sq) = o
                && let Some((tk, col)) = &sq.owned_by
                && let Some(t) = s.table(tk)
                && t.schema == sq.schema
                && t.cols.iter().any(|c| &c.name == col)
            {
                self.line(&format!("ALTER SEQUENCE {} OWNED BY {}.{col};", q(sq.schema, k), q(t.schema, tk)));
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Table(t) = o {
                self.foreign_keys(k, t);
            }
        }
        for (k, o) in &s.objs {
            if let Obj::Index(ix) = o {
                self.index(k, ix);
            }
        }
        for (k, o) in &s.objs {
            if let Obj::View(v) = o
                && let Some(t) = s.table(&v.table)
            {
                let mut seen = BTreeSet::new();
                let cols: Vec<&String> = v.cols.iter().filter(|c| t.cols.iter().any(|tc| &tc.name == *c) && seen.insert(*c)).collect();
                if let Some(first) = cols.first() {
                    let list: Vec<&str> = cols.iter().map(|c| c.as_str()).collect();
                    let filter = if v.filter { format!(" WHERE {first} IS NOT NULL") } else { String::new() };
                    self.line(&format!(
                        "CREATE VIEW {} AS SELECT {} FROM {}{filter};",
                        q(v.schema, k),
                        list.join(", "),
                        q(t.schema, &v.table)
                    ));
                }
            }
        }
        self.out
    }

    fn table(&mut self, key: &str, t: &Table) {
        let name = q(t.schema, key);
        let mut items = Vec::new();
        for c in &t.cols {
            let (ty, kind) = self.ty(&c.ty);
            let mut sql = format!("{} {ty}", c.name);
            let identity = c.identity.filter(|_| matches!(c.ty, Ty::Int2 | Ty::Int4 | Ty::Int8));
            if let Some(always) = identity {
                sql.push_str(if always { " GENERATED ALWAYS AS IDENTITY" } else { " GENERATED BY DEFAULT AS IDENTITY" });
            }
            if c.not_null {
                sql.push_str(" NOT NULL");
            }
            if identity.is_none() {
                match &c.default {
                    Some(ColDefault::Literal(v)) => {
                        if let Some(lit) = Self::literal(&kind, *v) {
                            let _ = write!(sql, " DEFAULT {lit}");
                        }
                    }
                    Some(ColDefault::Next(seq)) => {
                        if let Some(Obj::Sequence(sq)) = self.s.objs.get(seq)
                            && kind == Kind::Int
                        {
                            let _ = write!(sql, " DEFAULT nextval('{}')", q(sq.schema, seq));
                        }
                    }
                    None => {}
                }
            }
            items.push(sql);
        }
        if let Some(pk) = &t.pk
            && let Some(cols) = self.key_cols(t, &pk.cols)
        {
            let name = if pk.named { format!("CONSTRAINT {} ", pk.id) } else { String::new() };
            items.push(format!("{name}PRIMARY KEY ({})", cols.join(", ")));
        }
        for u in &t.uniques {
            if let Some(cols) = self.key_cols(t, &u.cols) {
                let name = if u.named { format!("CONSTRAINT {} ", u.id) } else { String::new() };
                items.push(format!("{name}UNIQUE ({})", cols.join(", ")));
            }
        }
        for c in &t.checks {
            if let Some(kind) = self.col_kind(t, &c.col) {
                let name = if c.named { format!("CONSTRAINT {} ", c.id) } else { String::new() };
                items.push(format!("{name}CHECK ({})", Self::check_expr(&c.col, &kind, c.variant)));
            }
        }
        if items.is_empty() {
            self.line(&format!("CREATE TABLE {name} ();"));
        } else {
            let part = match self.partition_key(t) {
                Some(p) => format!(" PARTITION BY {} ({})", if p.kind == PartKind::Range { "RANGE" } else { "LIST" }, p.key),
                None => String::new(),
            };
            self.line(&format!("CREATE TABLE {name} (\n    {}\n){part};", items.join(",\n    ")));
        }
        if let Some(p) = self.partition_key(t) {
            let mut bounds = BTreeSet::new();
            for part in &p.parts {
                if !bounds.insert(part.bound) {
                    continue;
                }
                let spec = match (part.bound, p.kind) {
                    (None, _) => "DEFAULT".to_owned(),
                    (Some(b), PartKind::Range) => format!("FOR VALUES FROM ({}) TO ({})", u32::from(b) * 100, (u32::from(b) + 1) * 100),
                    (Some(b), PartKind::List) => format!("FOR VALUES IN ({}, {})", u32::from(b) * 10, u32::from(b) * 10 + 1),
                };
                self.line(&format!("CREATE TABLE {} PARTITION OF {name} {spec};", q(t.schema, &part.name)));
            }
        }
        if let Some(v) = t.comment {
            self.line(&format!("COMMENT ON TABLE {name} IS 'table {v}';"));
        }
        for c in &t.cols {
            if let Some(v) = c.comment {
                self.line(&format!("COMMENT ON COLUMN {name}.{} IS 'column {v}';", c.name));
            }
        }
    }

    fn foreign_keys(&mut self, key: &str, t: &Table) {
        for fk in &t.fks {
            let Some(col) = t.cols.iter().find(|c| c.name == fk.col) else { continue };
            let Some(rt) = self.s.table(&fk.table) else { continue };
            let Some((rcol, rty)) = self.single_pk(&fk.table) else { continue };
            let (ty, kind) = self.ty(&col.ty);
            let compatible = ty == rty || (kind == Kind::Int && ["smallint", "integer", "bigint"].contains(&rty.as_str()));
            if !compatible {
                continue;
            }
            let name = if fk.named { format!(" CONSTRAINT {}", fk.id) } else { String::new() };
            let action = ["", " ON DELETE CASCADE", " ON DELETE SET NULL", " ON DELETE RESTRICT"][usize::from(fk.on_delete % 4)];
            self.line(&format!(
                "ALTER TABLE {} ADD{name} FOREIGN KEY ({}) REFERENCES {} ({rcol}){action};",
                q(t.schema, key),
                fk.col,
                q(rt.schema, &fk.table)
            ));
        }
    }

    fn index(&mut self, key: &str, ix: &Index) {
        let Some(t) = self.s.table(&ix.table) else { return };
        let mut seen = BTreeSet::new();
        let cols: Vec<(String, bool, Kind)> = ix
            .cols
            .iter()
            .filter_map(|(c, desc)| self.col_kind(t, c).filter(Kind::indexable).map(|k| (c.clone(), *desc, k)))
            .filter(|(c, _, _)| seen.insert(c.clone()))
            .collect();
        let Some((first, _, first_kind)) = cols.first() else { return };
        let hash = ix.hash && cols.len() == 1 && !ix.unique;
        let lower = ix.lower && *first_kind.base() == Kind::Text;
        let mut unique = ix.unique && !lower;
        if unique && let Some(p) = self.partition_key(t) {
            unique = cols.iter().any(|(c, _, _)| c == &p.key);
        }
        let list: Vec<String> = cols
            .iter()
            .enumerate()
            .map(|(i, (c, desc, _))| {
                let expr = if i == 0 && lower { format!("(lower({c}))") } else { c.clone() };
                if *desc && !hash { format!("{expr} DESC") } else { expr }
            })
            .collect();
        let partial = if ix.partial { format!(" WHERE {first} IS NOT NULL") } else { String::new() };
        self.line(&format!(
            "CREATE {}INDEX {key} ON {}{} ({}){partial};",
            if unique { "UNIQUE " } else { "" },
            q(t.schema, &ix.table),
            if hash { " USING hash" } else { "" },
            list.join(", ")
        ));
    }
}

fn render(s: &Schema) -> String {
    Render { s, out: String::new() }.render()
}

// ---------------------------------------------------------------------------------------------
// Generation and edits.

struct Gen {
    rng: Rng,
    next: u32,
}

const LABELS: [&str; 6] = ["red", "green", "blue", "cyan", "teal", "gold"];

impl Gen {
    fn new(seed: u64) -> Gen {
        Gen { rng: Rng::new(seed), next: 0 }
    }

    fn name(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn schema_name(&mut self) -> &'static str {
        if self.rng.chance(25) { "app" } else { "public" }
    }

    /// A column type: mostly builtin, sometimes an enum, domain or composite of `s`.
    fn ty(&mut self, s: &Schema) -> Ty {
        if self.rng.chance(20) {
            let users = s.keys_where(|o| matches!(o, Obj::Enum { .. } | Obj::Domain(_) | Obj::Composite { .. }));
            if let Some(k) = self.rng.pick(&users) {
                return Ty::User(k);
            }
        }
        BUILTIN[self.rng.below(BUILTIN.len())].clone()
    }

    fn column(&mut self, s: &Schema) -> Column {
        let ty = self.ty(s);
        let identity = (matches!(ty, Ty::Int4 | Ty::Int8) && self.rng.chance(10)).then(|| self.rng.chance(50));
        let default = if self.rng.chance(30) {
            let seqs = s.keys_where(|o| matches!(o, Obj::Sequence(_)));
            match self.rng.pick(&seqs) {
                Some(seq) if self.rng.chance(30) => Some(ColDefault::Next(seq)),
                _ => Some(ColDefault::Literal(self.rng.small())),
            }
        } else {
            None
        };
        Column {
            name: self.name("c"),
            ty,
            not_null: identity.is_some() || self.rng.chance(30),
            default,
            identity,
            comment: self.rng.chance(10).then(|| self.rng.small()),
        }
    }

    fn key(&mut self, prefix: &str, cols: Vec<String>) -> Key {
        Key { id: self.name(prefix), named: self.rng.chance(50), cols }
    }

    fn some_cols(&mut self, t: &Table, max: usize) -> Vec<String> {
        let n = self.rng.range(1, max.min(t.cols.len()).max(1));
        (0..n).filter_map(|_| self.rng.pick(&t.cols).map(|c| c.name)).collect()
    }

    fn table(&mut self, s: &Schema) -> Table {
        let mut t = Table {
            schema: self.schema_name(),
            cols: Vec::new(),
            pk: None,
            uniques: Vec::new(),
            checks: Vec::new(),
            fks: Vec::new(),
            partition: None,
            comment: self.rng.chance(15).then(|| self.rng.small()),
        };
        for _ in 0..self.rng.range(1, 5) {
            let c = self.column(s);
            t.cols.push(c);
        }
        if self.rng.chance(70) {
            // Most keys are one integer column, so foreign keys have something to reference.
            let id = Column {
                name: self.name("id"),
                ty: self.rng.pick(&[Ty::Int4, Ty::Int8]).unwrap_or(Ty::Int4),
                not_null: true,
                default: None,
                identity: None,
                comment: None,
            };
            t.cols.insert(0, id.clone());
            t.pk = Some(self.key("pk", vec![id.name]));
        } else if self.rng.chance(30) {
            let cols = self.some_cols(&t, 2);
            t.pk = Some(self.key("pk", cols));
        }
        if self.rng.chance(30) {
            let cols = self.some_cols(&t, 2);
            let u = self.key("uq", cols);
            t.uniques.push(u);
        }
        for _ in 0..self.rng.range(0, 2) {
            self.add_check(&mut t);
        }
        if self.rng.chance(15)
            && let Some(id) = t.cols.first().filter(|c| matches!(c.ty, Ty::Int4 | Ty::Int8)).map(|c| c.name.clone())
        {
            let kind = if self.rng.chance(50) { PartKind::Range } else { PartKind::List };
            let mut parts = Vec::new();
            for _ in 0..self.rng.range(1, 3) {
                parts.push(self.part());
            }
            t.partition = Some(PartitionBy { kind, key: id, parts });
        }
        t
    }

    fn part(&mut self) -> Part {
        Part { name: self.name("p"), bound: (!self.rng.chance(15)).then(|| self.rng.small()) }
    }

    fn add_check(&mut self, t: &mut Table) {
        if let Some(c) = self.rng.pick(&t.cols) {
            let id = self.name("ck");
            t.checks.push(Check { id, named: self.rng.chance(50), col: c.name, variant: self.rng.small() });
        }
    }

    fn add_fk(&mut self, s: &Schema, t: &mut Table) {
        let tables = s.tables();
        let (Some(target), Some(col)) = (self.rng.pick(&tables), self.rng.pick(&t.cols)) else { return };
        let id = self.name("fk");
        t.fks.push(Fk { id, named: self.rng.chance(50), col: col.name, table: target, on_delete: self.rng.small() });
    }

    fn index(&mut self, s: &Schema) -> Option<Index> {
        let table = self.rng.pick(&s.tables())?;
        let t = s.table(&table)?;
        let cols = self.some_cols(t, 3).into_iter().map(|c| (c, self.rng.chance(20))).collect();
        Some(Index {
            table,
            cols,
            unique: self.rng.chance(25),
            hash: self.rng.chance(10),
            lower: self.rng.chance(15),
            partial: self.rng.chance(15),
        })
    }

    fn sequence(&mut self, s: &Schema) -> Sequence {
        let owned_by = if self.rng.chance(30) {
            self.rng.pick(&s.tables()).and_then(|tk| s.table(&tk).and_then(|t| self.rng.pick(&t.cols)).map(|c| (tk, c.name)))
        } else {
            None
        };
        Sequence {
            schema: self.schema_name(),
            ty: self.rng.pick(&[Ty::Int2, Ty::Int4, Ty::Int8]).unwrap_or(Ty::Int8),
            start: self.rng.small() + 1,
            increment: self.rng.small() + 1,
            cache: self.rng.small() + 1,
            cycle: self.rng.chance(20),
            owned_by,
        }
    }

    fn labels(&mut self) -> Vec<String> {
        let n = self.rng.range(1, 4);
        let mut out: Vec<String> = Vec::new();
        for _ in 0..n {
            let l = LABELS[self.rng.below(LABELS.len())].to_owned();
            if !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }

    fn simple_ty(&mut self) -> Ty {
        self.rng.pick(&[Ty::Int4, Ty::Int8, Ty::Text, Ty::Bool, Ty::Numeric(10, 2)]).unwrap_or(Ty::Text)
    }

    fn domain(&mut self) -> Domain {
        Domain {
            schema: self.schema_name(),
            base: self.simple_ty(),
            not_null: self.rng.chance(20),
            default: self.rng.chance(30).then(|| self.rng.small()),
            check: self.rng.chance(40).then(|| self.rng.small()),
        }
    }

    fn composite(&mut self, s: &Schema) -> Obj {
        let enums = s.keys_where(|o| matches!(o, Obj::Enum { .. }));
        let mut attrs = Vec::new();
        for _ in 0..self.rng.range(1, 3) {
            let ty = match self.rng.pick(&enums) {
                Some(e) if self.rng.chance(20) => Ty::User(e),
                _ => self.simple_ty(),
            };
            attrs.push((self.name("a"), ty));
        }
        Obj::Composite { schema: self.schema_name(), attrs }
    }

    fn function(&mut self, s: &Schema) -> Function {
        // Half the time an overload of an existing function's name.
        let names: Vec<String> =
            s.objs.values().filter_map(|o| if let Obj::Function(f) = o { Some(f.name.clone()) } else { None }).collect();
        let name = match self.rng.pick(&names) {
            Some(n) if self.rng.chance(50) => n,
            _ => self.name("f"),
        };
        Function {
            schema: self.schema_name(),
            name,
            arg: self.rng.pick(&[Ty::Int4, Ty::Int8, Ty::Text]).unwrap_or(Ty::Int4),
            ret: self.rng.pick(&[Ty::Int4, Ty::Int8, Ty::Text]).unwrap_or(Ty::Int4),
            body: self.rng.small(),
            volatility: self.rng.small(),
            strict: self.rng.chance(30),
        }
    }

    fn view(&mut self, s: &Schema) -> Option<View> {
        let table = self.rng.pick(&s.tables())?;
        let cols = self.some_cols(s.table(&table)?, 3);
        Some(View { schema: self.schema_name(), table, cols, filter: self.rng.chance(30) })
    }

    fn insert(&mut self, s: &mut Schema, prefix: &str, o: Obj) {
        let k = self.name(prefix);
        s.objs.insert(k, o);
    }

    /// The `from` schema.
    fn schema(&mut self) -> Schema {
        let mut s = Schema::default();
        for _ in 0..self.rng.range(0, 2) {
            let labels = self.labels();
            let schema = self.schema_name();
            self.insert(&mut s, "e", Obj::Enum { schema, labels });
        }
        if self.rng.chance(30) {
            let d = self.domain();
            self.insert(&mut s, "d", Obj::Domain(d));
        }
        if self.rng.chance(20) {
            let c = self.composite(&s);
            self.insert(&mut s, "ct", c);
        }
        for _ in 0..self.rng.range(0, 2) {
            let q = self.sequence(&s);
            self.insert(&mut s, "s", Obj::Sequence(q));
        }
        for _ in 0..self.rng.range(1, 4) {
            let t = self.table(&s);
            self.insert(&mut s, "t", Obj::Table(t));
        }
        for tk in s.tables() {
            if self.rng.chance(35) {
                let mut t = s.table(&tk).cloned().unwrap_or_else(|| unreachable!());
                self.add_fk(&s, &mut t);
                s.objs.insert(tk, Obj::Table(t));
            }
        }
        for _ in 0..self.rng.range(0, 3) {
            if let Some(ix) = self.index(&s) {
                self.insert(&mut s, "ix", Obj::Index(ix));
            }
        }
        for _ in 0..self.rng.range(0, 2) {
            let f = self.function(&s);
            self.insert(&mut s, "fn", Obj::Function(f));
        }
        if self.rng.chance(30)
            && let Some(v) = self.view(&s)
        {
            self.insert(&mut s, "v", Obj::View(v));
        }
        s
    }

    /// One random edit; `false` when the chosen edit had nothing to act on.
    fn edit(&mut self, s: &mut Schema) -> bool {
        let keys: Vec<String> = s.objs.keys().cloned().collect();
        match self.rng.below(12) {
            0 => {
                // Add an object of a random kind.
                match self.rng.below(9) {
                    0 | 1 => {
                        let t = self.table(s);
                        self.insert(s, "t", Obj::Table(t));
                    }
                    2 => {
                        let labels = self.labels();
                        let schema = self.schema_name();
                        self.insert(s, "e", Obj::Enum { schema, labels });
                    }
                    3 => {
                        let q = self.sequence(s);
                        self.insert(s, "s", Obj::Sequence(q));
                    }
                    4 => {
                        let Some(ix) = self.index(s) else { return false };
                        self.insert(s, "ix", Obj::Index(ix));
                    }
                    5 => {
                        let d = self.domain();
                        self.insert(s, "d", Obj::Domain(d));
                    }
                    6 => {
                        let c = self.composite(s);
                        self.insert(s, "ct", c);
                    }
                    7 => {
                        let f = self.function(s);
                        self.insert(s, "fn", Obj::Function(f));
                    }
                    _ => {
                        let Some(v) = self.view(s) else { return false };
                        self.insert(s, "v", Obj::View(v));
                    }
                }
                true
            }
            1 => {
                let Some(k) = self.rng.pick(&keys) else { return false };
                s.objs.remove(&k);
                true
            }
            2 => {
                // Move an object to the other schema.
                let Some(k) = self.rng.pick(&keys) else { return false };
                let Some(sch) = s.objs.get_mut(&k).and_then(Obj::schema_mut) else { return false };
                *sch = if *sch == "app" { "public" } else { "app" };
                true
            }
            3..=7 => {
                let Some(k) = self.rng.pick(&s.tables()) else { return false };
                let mut t = s.table(&k).cloned().unwrap_or_else(|| unreachable!());
                let done = self.edit_table(s, &mut t);
                s.objs.insert(k, Obj::Table(t));
                done
            }
            _ => {
                let Some(k) = self.rng.pick(&keys) else { return false };
                let mut o = s.objs[&k].clone();
                let done = self.edit_obj(s, &mut o);
                s.objs.insert(k, o);
                done
            }
        }
    }

    fn edit_table(&mut self, s: &Schema, t: &mut Table) -> bool {
        let part_key = t.partition.as_ref().map(|p| p.key.clone());
        let n = t.cols.len();
        match self.rng.below(14) {
            0 => {
                let c = self.column(s);
                t.cols.push(c);
            }
            1 if n > 1 => {
                t.cols.remove(self.rng.below(n));
            }
            2 if n > 0 => {
                // A new type, except for the partition key, which Postgres cannot alter.
                let i = self.rng.below(n);
                if Some(&t.cols[i].name) == part_key.as_ref() {
                    return false;
                }
                t.cols[i].ty = self.ty(s);
            }
            3 if n > 0 => {
                let i = self.rng.below(n);
                t.cols[i].not_null = !t.cols[i].not_null;
            }
            4 if n > 0 => {
                let i = self.rng.below(n);
                let seqs = s.keys_where(|o| matches!(o, Obj::Sequence(_)));
                t.cols[i].default = match self.rng.below(3) {
                    0 => None,
                    1 => self.rng.pick(&seqs).map(ColDefault::Next),
                    _ => Some(ColDefault::Literal(self.rng.small())),
                };
            }
            5 if n > 0 => {
                let i = self.rng.below(n);
                t.cols[i].identity = match t.cols[i].identity {
                    Some(_) => None,
                    None => Some(self.rng.chance(50)),
                };
            }
            6 => {
                t.pk = match t.pk {
                    Some(_) if self.rng.chance(50) => None,
                    _ if n > 0 => {
                        let cols = self.some_cols(t, 2);
                        Some(self.key("pk", cols))
                    }
                    _ => return false,
                };
            }
            7 => {
                if !t.uniques.is_empty() && self.rng.chance(50) {
                    t.uniques.remove(self.rng.below(t.uniques.len()));
                } else if n > 0 {
                    let cols = self.some_cols(t, 2);
                    let u = self.key("uq", cols);
                    t.uniques.push(u);
                }
            }
            8 => {
                if !t.checks.is_empty() && self.rng.chance(60) {
                    let i = self.rng.below(t.checks.len());
                    if self.rng.chance(50) {
                        t.checks.remove(i);
                    } else {
                        t.checks[i].variant = t.checks[i].variant.wrapping_add(1);
                    }
                } else {
                    self.add_check(t);
                }
            }
            9 => {
                if !t.fks.is_empty() && self.rng.chance(60) {
                    let i = self.rng.below(t.fks.len());
                    if self.rng.chance(50) {
                        t.fks.remove(i);
                    } else {
                        t.fks[i].on_delete = t.fks[i].on_delete.wrapping_add(1);
                    }
                } else {
                    self.add_fk(s, t);
                }
            }
            10 => {
                let Some(p) = &mut t.partition else { return false };
                let parts = p.parts.len();
                match self.rng.below(3) {
                    0 => p.parts.push(self.part()),
                    1 if parts > 0 => {
                        p.parts.remove(self.rng.below(parts));
                    }
                    _ if parts > 0 => {
                        let i = self.rng.below(parts);
                        p.parts[i].bound = Some(self.rng.small());
                    }
                    _ => return false,
                }
            }
            11 => t.comment = if t.comment.is_some() && self.rng.chance(50) { None } else { Some(self.rng.small()) },
            12 if n > 0 => {
                let i = self.rng.below(n);
                t.cols[i].comment = if t.cols[i].comment.is_some() && self.rng.chance(50) { None } else { Some(self.rng.small()) };
            }
            _ => return false,
        }
        true
    }

    fn edit_obj(&mut self, s: &Schema, o: &mut Obj) -> bool {
        match o {
            Obj::Enum { labels, .. } => match self.rng.below(3) {
                0 => {
                    let free: Vec<&str> = LABELS.iter().copied().filter(|l| !labels.iter().any(|x| x == l)).collect();
                    let Some(l) = self.rng.pick(&free) else { return false };
                    let at = self.rng.below(labels.len() + 1);
                    labels.insert(at, l.to_owned());
                }
                1 if labels.len() > 1 => {
                    labels.remove(self.rng.below(labels.len()));
                }
                _ => {
                    // A renamed value.
                    let free: Vec<&str> = LABELS.iter().copied().filter(|l| !labels.iter().any(|x| x == l)).collect();
                    let (Some(l), false) = (self.rng.pick(&free), labels.is_empty()) else { return false };
                    let i = self.rng.below(labels.len());
                    labels[i] = l.to_owned();
                }
            },
            Obj::Domain(d) => match self.rng.below(4) {
                0 => d.not_null = !d.not_null,
                1 => d.default = if d.default.is_some() && self.rng.chance(50) { None } else { Some(self.rng.small()) },
                2 => d.check = if d.check.is_some() && self.rng.chance(50) { None } else { Some(self.rng.small()) },
                _ => d.base = self.simple_ty(),
            },
            Obj::Composite { attrs, .. } => match self.rng.below(3) {
                0 => {
                    let ty = self.simple_ty();
                    attrs.push((self.name("a"), ty));
                }
                1 if attrs.len() > 1 => {
                    attrs.remove(self.rng.below(attrs.len()));
                }
                _ => {
                    let i = self.rng.below(attrs.len().max(1));
                    let ty = self.simple_ty();
                    let Some(a) = attrs.get_mut(i) else { return false };
                    a.1 = ty;
                }
            },
            Obj::Sequence(q) => match self.rng.below(6) {
                0 => q.start = self.rng.small() + 1,
                1 => q.increment = self.rng.small() + 1,
                2 => q.cache = self.rng.small() + 1,
                3 => q.cycle = !q.cycle,
                4 => q.ty = self.rng.pick(&[Ty::Int2, Ty::Int4, Ty::Int8]).unwrap_or(Ty::Int8),
                _ => {
                    q.owned_by = match q.owned_by {
                        Some(_) => None,
                        None => {
                            let tk = self.rng.pick(&s.tables());
                            tk.and_then(|tk| s.table(&tk).and_then(|t| self.rng.pick(&t.cols)).map(|c| (tk, c.name)))
                        }
                    }
                }
            },
            Obj::Function(f) => match self.rng.below(5) {
                0 => f.body = f.body.wrapping_add(1),
                1 => f.volatility = f.volatility.wrapping_add(1),
                2 => f.strict = !f.strict,
                3 => f.ret = self.rng.pick(&[Ty::Int4, Ty::Int8, Ty::Text]).unwrap_or(Ty::Int4),
                _ => f.arg = self.rng.pick(&[Ty::Int4, Ty::Int8, Ty::Text]).unwrap_or(Ty::Int4),
            },
            Obj::Index(ix) => match self.rng.below(5) {
                0 => ix.unique = !ix.unique,
                1 => ix.partial = !ix.partial,
                2 => ix.lower = !ix.lower,
                3 => {
                    let Some(c) = ix.cols.first_mut() else { return false };
                    c.1 = !c.1;
                }
                _ => {
                    let Some(t) = s.table(&ix.table) else { return false };
                    let cols = self.some_cols(t, 3);
                    ix.cols = cols.into_iter().map(|c| (c, false)).collect();
                }
            },
            Obj::View(v) => {
                if self.rng.chance(50) {
                    v.filter = !v.filter;
                } else {
                    let Some(t) = s.table(&v.table) else { return false };
                    v.cols = self.some_cols(t, 3);
                }
            }
            Obj::Table(_) => return false,
        }
        true
    }
}

/// The pair for a seed: `from`, and `to` as `from` with one to four edits.
fn generate(seed: u64) -> (Schema, Schema) {
    let mut g = Gen::new(seed);
    let from = g.schema();
    let mut to = from.clone();
    let edits = g.rng.range(1, 4);
    let mut done = 0;
    for _ in 0..edits * 4 {
        if done == edits {
            break;
        }
        if g.edit(&mut to) {
            done += 1;
        }
    }
    (from, to)
}

// ---------------------------------------------------------------------------------------------
// Known bugs: an open issue each, and how to tell its failures. A failure that matches one is
// counted under it and does not fail the run, so the run reports new bugs only. Remove an entry
// when its issue is fixed: a run by hand prints how often each matched.

#[derive(Clone, Copy, PartialEq)]
enum On {
    Both,
    /// pgmem only: Postgres passes these pairs.
    Pgmem,
    /// Postgres only: pgmem passes these pairs.
    Postgres,
}

struct Known {
    issue: &'static str,
    on: On,
    matches: fn(&Failure, &(Schema, Schema)) -> bool,
}

const KNOWN: &[Known] = &[
    // A dependent of a column whose type changes (here a view) is not dropped and recreated.
    Known {
        issue: "tinkworks/pgmig#45",
        on: On::Both,
        matches: |f, _| {
            f.detail.starts_with("cannot alter type of a column used by a view or rule")
                || (f.stage == "plan" && f.detail.starts_with("the changes depend on each other in a cycle") && f.detail.contains(" VIEW "))
        },
    },
    // A type change with no cast between the types is planned as `USING col::type`, or without
    // `USING` when the old type's schema is gone.
    Known {
        issue: "tinkworks/pgmig#250",
        on: On::Both,
        matches: |f, _| {
            f.stage == "apply"
                && ((f.detail.starts_with("cannot cast type ") && f.plan.contains(" USING "))
                    || (f.detail.starts_with("column ") && f.detail.contains(" cannot be cast automatically to type ")))
        },
    },
    // A partition created into the range another partition leaves, before that one is detached.
    Known {
        issue: "tinkworks/pgmig#252",
        on: On::Both,
        matches: |f, _| {
            f.stage == "apply"
                && (f.detail.contains(" would overlap partition ") || f.detail.contains(" conflicts with existing default partition "))
                && (f.plan.contains(" DETACH PARTITION ") || f.plan.contains("DROP TABLE "))
        },
    },
    // `if_exists` writes `ALTER INDEX IF EXISTS ... ATTACH PARTITION`.
    Known {
        issue: "tinkworks/pgmig#253",
        on: On::Both,
        matches: |f, _| f.stage == "apply" && f.detail.starts_with("syntax error at or near") && f.plan.contains("ALTER INDEX IF EXISTS "),
    },
    // A partition of a table a foreign key references is dropped without being detached: refused,
    // or with `CASCADE` the foreign key goes too.
    Known {
        issue: "tinkworks/pgmig#254",
        on: On::Postgres,
        matches: |f, pair| {
            drops_partition(f, pair)
                && ((f.stage == "apply" && f.detail.contains("because other objects depend on it"))
                    || (f.stage == "left to change" && f.detail.starts_with("AddConstraint")))
        },
    },
    // A self-referencing foreign key added or dropped with the primary key it references.
    Known {
        issue: "tinkworks/pgmig#251",
        on: On::Both,
        matches: |f, pair| f.stage == "plan" && f.detail.starts_with("the changes depend on each other in a cycle") && self_fk(pair),
    },
    // A constraint dropped from a partitioned table stays on its partitions (fixed in pgmem 0.2.1).
    Known {
        issue: "tinkworks/pgmem#337",
        on: On::Pgmem,
        matches: |f, pair| matches!(f.stage, "apply" | "left to change") && alters_partitioned(f, pair, "DROP CONSTRAINT"),
    },
    // `DROP IDENTITY` on a partitioned table does not reach its partitions.
    Known {
        issue: "tinkworks/pgmem#473",
        on: On::Pgmem,
        matches: |f, pair| f.stage == "left to change" && alters_partitioned(f, pair, "ALTER COLUMN") && f.plan.contains(" DROP IDENTITY"),
    },
    // A doubled quote earlier in a batch makes `ON ONLY <table>` a syntax error.
    Known {
        issue: "tinkworks/pgmem#475",
        on: On::Pgmem,
        matches: |f, _| {
            f.stage == "apply"
                && f.detail.starts_with("syntax error at or near")
                && f.detail.contains("''")
                && f.detail.contains(" ON ONLY ")
        },
    },
    // `RENAME VALUE` leaves column defaults naming the old value.
    Known {
        issue: "tinkworks/pgmem#476",
        on: On::Pgmem,
        matches: |f, _| f.stage == "apply" && f.detail.starts_with("invalid input value for enum") && f.plan.contains(" RENAME VALUE "),
    },
    // `ALTER COLUMN TYPE` on an empty table evaluates the converted default.
    Known {
        issue: "tinkworks/pgmem#474",
        on: On::Pgmem,
        matches: |f, _| f.stage == "apply" && f.detail.starts_with("value too long for type") && f.plan.contains(" TYPE "),
    },
];

fn self_fk(pair: &(Schema, Schema)) -> bool {
    [&pair.0, &pair.1].iter().any(|s| s.objs.iter().any(|(k, o)| matches!(o, Obj::Table(t) if t.fks.iter().any(|fk| &fk.table == k))))
}

/// Whether the plan drops a partition of `from`.
fn drops_partition(f: &Failure, pair: &(Schema, Schema)) -> bool {
    pair.0.objs.values().any(|o| {
        matches!(o, Obj::Table(t) if t.partition.as_ref().is_some_and(|p| p.parts.iter().any(|part| {
            let name = format!(" {}", q(t.schema, &part.name));
            f.plan.lines().any(|l| l.starts_with("DROP TABLE") && (l.ends_with(&format!("{name};")) || l.contains(&format!("{name} "))))
        })))
    })
}

/// Whether the plan has `ALTER TABLE <t> <what>` for a table `t` partitioned in `from`.
fn alters_partitioned(f: &Failure, pair: &(Schema, Schema), what: &str) -> bool {
    pair.0.objs.iter().any(
        |(k, o)| matches!(o, Obj::Table(t) if t.partition.is_some() && f.plan.contains(&format!("ALTER TABLE {} {what}", q(t.schema, k)))),
    )
}

/// The open issue a failure is, on this backend.
fn known_issue(f: &Failure, pair: &(Schema, Schema)) -> Option<&'static str> {
    let here = if postgres_dsn().is_none() { On::Pgmem } else { On::Postgres };
    KNOWN.iter().find(|k| (k.on == On::Both || k.on == here) && (k.matches)(f, pair)).map(|k| k.issue)
}

/// A plan the planner refuses with a reason (`unsupported changes`) is a documented limit, not a
/// broken round trip: counted, by the kind of object and change, and not a failure.
fn refusal(f: &Failure) -> Option<String> {
    let rest = f.detail.strip_prefix("unsupported changes: ").filter(|_| f.stage == "plan")?;
    // "composite type public.ct3: attribute a4 cannot change type from ..." -> "composite: attribute cannot change"
    let kind = rest.split_whitespace().next().unwrap_or("");
    let what = rest.split_once(": ").map_or(rest, |(_, w)| w);
    let mut words = Vec::new();
    for w in what.split_whitespace() {
        if !w.contains(['.', '\'', '(']) && !w.chars().any(|c| c.is_ascii_digit()) {
            words.push(w);
        }
        if matches!(w, "change" | "become") {
            break;
        }
    }
    Some(format!("{kind}: {}", words.join(" ")))
}

// ---------------------------------------------------------------------------------------------
// The round trip.

#[derive(Debug)]
struct Failure {
    stage: &'static str,
    detail: String,
    plan: String,
}

impl Failure {
    /// What identifies the bug across pairs: the stage and the message with names and numbers
    /// blanked.
    fn signature(&self) -> String {
        let first = self.detail.lines().next().unwrap_or("");
        let mut out = String::new();
        let mut prev_digit = false;
        for ch in first.chars() {
            if ch.is_ascii_digit() {
                if !prev_digit {
                    out.push('#');
                }
                prev_digit = true;
            } else {
                out.push(ch);
                prev_digit = false;
            }
        }
        format!("{}: {}", self.stage, out.chars().take(160).collect::<String>())
    }
}

fn fail(stage: &'static str, detail: impl ToString, plan: &str) -> Failure {
    Failure { stage, detail: detail.to_string(), plan: plan.to_owned() }
}

/// Load `from` into a target and `to` into a shadow, plan, apply, and check nothing is left.
fn round_trip(from_sql: &str, to_sql: &str, opts: &PlanOptions) -> Result<(), Failure> {
    let target = TestDb::new();
    let mut conn = target.connect();
    if !from_sql.is_empty() {
        conn.batch(from_sql).map_err(|e| fail("load from (generator bug)", e, ""))?;
    }
    let a = inspect(&mut conn).map_err(|e| fail("inspect from", e, ""))?;
    let (mut sh, _shadow_db) = shadow();
    sh.load(to_sql).map_err(|e| fail("load to (generator bug)", e, ""))?;
    let b = inspect(sh.conn()).map_err(|e| fail("inspect to", e, ""))?;
    let changes = diff_with_casts(&a, &b, sh.conn());
    let planned = plan_with(&changes, opts).map_err(|e| fail("plan", e, ""))?;
    let sql = planned.to_sql();
    for unit in planned.units() {
        let script = planned.unit_sql(&unit);
        let script = if unit.transactional { format!("BEGIN;\n{script}COMMIT;") } else { script };
        if let Err(e) = conn.batch(&script) {
            return Err(fail("apply", format!("{e}\n-- in the unit\n{script}"), &sql));
        }
    }
    let applied = inspect(&mut conn).map_err(|e| fail("inspect after apply", e, &sql))?;
    let left = diff(&applied, &b);
    if !left.is_empty() {
        let again = plan_with(&left, &PlanOptions::default()).map(|p| p.to_sql()).unwrap_or_default();
        let kinds: Vec<String> = left.iter().map(|c| format!("{c:?}").split(['(', ' ', '{']).next().unwrap_or("").to_owned()).collect();
        return Err(fail("left to change", format!("{}\n{again}{left:#?}", kinds.join(", ")), &sql));
    }
    let (fa, fb) = (fingerprint(&applied), fingerprint(&b));
    if fa != fb {
        return Err(fail("fingerprint", format!("after apply {fa}, to {fb}"), &sql));
    }
    Ok(())
}

/// The plan options of a seed: each policy on for about one pair in five.
fn options(seed: u64) -> PlanOptions {
    let mut rng = Rng::new(seed ^ 0x0505_EED0_0F7A_B1E5);
    PlanOptions {
        concurrent_indexes: rng.chance(20),
        if_exists: rng.chance(20),
        cascade: rng.chance(20),
        not_valid_constraints: rng.chance(20),
        set_not_null_via_check: rng.chance(20),
        ..PlanOptions::default()
    }
}

/// The options that are on, as `options.toml` of a corpus case writes them.
fn options_toml(o: &PlanOptions) -> String {
    let on = [
        ("concurrent_indexes", o.concurrent_indexes),
        ("if_exists", o.if_exists),
        ("cascade", o.cascade),
        ("not_valid_constraints", o.not_valid_constraints),
        ("set_not_null_via_check", o.set_not_null_via_check),
    ];
    on.iter().filter(|(_, b)| *b).map(|(k, _)| format!("{k} = true\n")).collect()
}

fn check(pair: &(Schema, Schema), opts: &PlanOptions) -> Result<(), Failure> {
    round_trip(&render(&pair.0), &render(&pair.1), opts)
}

// ---------------------------------------------------------------------------------------------
// Shrinking: greedy, one candidate at a time, keeping one while it fails with the same signature.

fn candidates(pair: &(Schema, Schema)) -> Vec<(Schema, Schema)> {
    let (from, to) = pair;
    let mut out = Vec::new();
    let keys: BTreeSet<&String> = from.objs.keys().chain(to.objs.keys()).collect();
    // Whole objects, from both sides; then an object made the same on both sides.
    for k in &keys {
        let mut c = pair.clone();
        c.0.objs.remove(*k);
        c.1.objs.remove(*k);
        out.push(c);
    }
    for k in &keys {
        for (src, dst) in [(0, 1), (1, 0)] {
            let mut c = pair.clone();
            let sides = [&pair.0, &pair.1];
            match sides[src].objs.get(*k) {
                Some(o) => {
                    let d = if dst == 0 { &mut c.0 } else { &mut c.1 };
                    d.objs.insert((*k).clone(), o.clone());
                }
                None => {
                    let d = if dst == 0 { &mut c.0 } else { &mut c.1 };
                    d.objs.remove(*k);
                }
            }
            out.push(c);
        }
    }
    // Parts of a table, from both sides.
    for k in &keys {
        let names: BTreeSet<String> = [from.table(k), to.table(k)]
            .into_iter()
            .flatten()
            .flat_map(|t| {
                t.cols
                    .iter()
                    .map(|c| c.name.clone())
                    .chain(t.uniques.iter().map(|u| u.id.clone()))
                    .chain(t.checks.iter().map(|c| c.id.clone()))
                    .chain(t.fks.iter().map(|f| f.id.clone()))
                    .chain(t.pk.iter().map(|p| p.id.clone()))
                    .chain(t.partition.iter().flat_map(|p| p.parts.iter().map(|p| p.name.clone())))
                    .chain(["(partition)".to_owned(), "(comments)".to_owned(), "(defaults)".to_owned(), "(not null)".to_owned()])
            })
            .collect();
        for name in names {
            let mut c = pair.clone();
            for s in [&mut c.0, &mut c.1] {
                if let Some(Obj::Table(t)) = s.objs.get_mut(*k) {
                    strip(t, &name);
                }
            }
            out.push(c);
        }
    }
    out.retain(|c| c != pair);
    out
}

/// Remove the part of a table called `name`, or one of the pseudo-parts in parentheses.
fn strip(t: &mut Table, name: &str) {
    match name {
        "(partition)" => t.partition = None,
        "(comments)" => {
            t.comment = None;
            t.cols.iter_mut().for_each(|c| c.comment = None);
        }
        "(defaults)" => t.cols.iter_mut().for_each(|c| c.default = None),
        "(not null)" => t.cols.iter_mut().for_each(|c| c.not_null = false),
        _ => {
            t.cols.retain(|c| c.name != name);
            t.uniques.retain(|u| u.id != name);
            t.checks.retain(|c| c.id != name);
            t.fks.retain(|f| f.id != name);
            if t.pk.as_ref().is_some_and(|p| p.id == name) {
                t.pk = None;
            }
            if let Some(p) = &mut t.partition {
                p.parts.retain(|p| p.name != name);
            }
        }
    }
}

fn shrink(pair: (Schema, Schema), opts: &PlanOptions, signature: &str, budget: Duration) -> ((Schema, Schema), Failure, usize) {
    let start = Instant::now();
    let mut cur = pair;
    let mut last = None;
    let mut tries = 0;
    'outer: while start.elapsed() < budget {
        for c in candidates(&cur) {
            if start.elapsed() >= budget {
                break 'outer;
            }
            tries += 1;
            if let Err(f) = check(&c, opts)
                && f.signature() == signature
            {
                cur = c;
                last = Some(f);
                continue 'outer;
            }
        }
        break;
    }
    let f = match last {
        Some(f) => f,
        None => check(&cur, opts).err().unwrap_or_else(|| fail("shrink", "the pair no longer fails", "")),
    };
    (cur, f, tries)
}

// ---------------------------------------------------------------------------------------------
// The tests.

struct Config {
    seed: u64,
    count: u64,
    shrink: Duration,
}

fn env_u64(name: &str) -> Option<u64> {
    let v = std::env::var(name).ok().filter(|v| !v.is_empty())?;
    Some(v.trim().parse().unwrap_or_else(|_| panic!("{name}={v}: expected a non-negative integer")))
}

impl Config {
    fn from_env() -> Config {
        let default_count = if postgres_dsn().is_some() { DEFAULT_COUNT_POSTGRES } else { DEFAULT_COUNT_PGMEM };
        Config {
            seed: env_u64("PGMIG_GEN_SEED").unwrap_or(DEFAULT_SEED),
            count: env_u64("PGMIG_GEN_COUNT").unwrap_or(default_count),
            shrink: Duration::from_secs(env_u64("PGMIG_GEN_SHRINK_SECS").unwrap_or(DEFAULT_SHRINK_SECS)),
        }
    }
}

const SHARDS: u64 = 8;

fn report(seed: u64, pair: &(Schema, Schema), opts: &PlanOptions, f: &Failure) -> String {
    format!(
        "seed {seed}: {}\n-- options.toml\n{}-- from.sql\n{}-- to.sql\n{}-- plan.sql\n{}-- error\n{}\n",
        f.stage,
        options_toml(opts),
        render(&pair.0),
        render(&pair.1),
        f.plan,
        f.detail
    )
}

fn run_shard(shard: u64) {
    let cfg = Config::from_env();
    let started = Instant::now();
    let mut passed = 0u64;
    let mut known = BTreeMap::<&str, Vec<u64>>::new();
    let mut refused = BTreeMap::<String, u64>::new();
    // Failures by signature: the seeds, and the report of the first (shrunk when cheap).
    let mut failures: BTreeMap<String, (Vec<u64>, String)> = BTreeMap::new();
    for i in (shard..cfg.count).step_by(usize::try_from(SHARDS).unwrap_or(1)) {
        let seed = cfg.seed.wrapping_add(i);
        let pair = generate(seed);
        let opts = options(seed);
        let f = match check(&pair, &opts) {
            Ok(()) => {
                passed += 1;
                continue;
            }
            Err(f) => f,
        };
        if let Some(issue) = known_issue(&f, &pair) {
            known.entry(issue).or_default().push(seed);
            continue;
        }
        if let Some(why) = refusal(&f) {
            *refused.entry(why).or_default() += 1;
            continue;
        }
        let sig = f.signature();
        if let Some((seeds, _)) = failures.get_mut(&sig) {
            seeds.push(seed);
            continue;
        }
        let mut text = report(seed, &pair, &opts, &f);
        if !cfg.shrink.is_zero() {
            let (small, sf, tries) = shrink(pair, &opts, &sig, cfg.shrink);
            let _ = write!(text, "\n== shrunk ({tries} tries)\n{}", report(seed, &small, &opts, &sf));
        }
        println!("== generated pair failed on {}: {sig}\n{text}", backend_name());
        failures.insert(sig, (vec![seed], text));
    }
    let failed: usize = failures.values().map(|(s, _)| s.len()).sum();
    println!(
        "generated pairs, shard {shard}/{SHARDS} on {}: seed {} count {}: {passed} passed, {} known, {} refused, {failed} failed, in {:.1?}",
        backend_name(),
        cfg.seed,
        cfg.count,
        known.values().map(Vec::len).sum::<usize>(),
        refused.values().sum::<u64>(),
        started.elapsed()
    );
    for (issue, seeds) in &known {
        let shown: Vec<String> = seeds.iter().take(5).map(u64::to_string).collect();
        println!("  known {issue}: {} (seeds {})", seeds.len(), shown.join(" "));
    }
    for (why, n) in &refused {
        println!("  refused {n} x {why}");
    }
    let mut summary = String::new();
    for (sig, (seeds, _)) in &failures {
        let shown: Vec<String> = seeds.iter().take(10).map(u64::to_string).collect();
        let _ = writeln!(summary, "  {} x {sig} (seeds {})", seeds.len(), shown.join(" "));
    }
    assert!(
        failures.is_empty(),
        "generated pairs failed (replay one with PGMIG_GEN_SEED=<seed> PGMIG_GEN_COUNT=1):\n{summary}\nthe first of each, above"
    );
}

macro_rules! shards {
    ($($name:ident = $n:expr),* $(,)?) => {
        $(#[test] fn $name() { run_shard($n); })*
        /// Fails if `SHARDS` and the tests above disagree: a shard without a test would skip its pairs.
        #[test]
        fn every_shard_has_a_test() {
            assert_eq!([$($n),*].len() as u64, SHARDS);
        }
    };
}

shards!(shard_0 = 0, shard_1 = 1, shard_2 = 2, shard_3 = 3, shard_4 = 4, shard_5 = 5, shard_6 = 6, shard_7 = 7);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_is_one_pair() {
        assert_eq!(generate(7), generate(7));
        assert_ne!(generate(7), generate(8));
    }

    /// The SplitMix64 sequence is part of what a seed means: a seed printed by one run replays the same
    /// pair on every machine.
    #[test]
    fn splitmix_is_stable() {
        let mut r = Rng(0);
        assert_eq!(r.next(), 0xE220_A839_7B1D_CDAF);
    }

    #[test]
    fn references_to_missing_objects_are_left_out() {
        let mut s = Schema::default();
        let t = Table {
            schema: "public",
            cols: vec![Column {
                name: "c1".into(),
                ty: Ty::User("e9".into()),
                not_null: false,
                default: Some(ColDefault::Next("s9".into())),
                identity: None,
                comment: None,
            }],
            pk: None,
            uniques: vec![],
            checks: vec![],
            fks: vec![Fk { id: "fk1".into(), named: true, col: "c1".into(), table: "t9".into(), on_delete: 0 }],
            partition: None,
            comment: None,
        };
        s.objs.insert("t1".into(), Obj::Table(t));
        s.objs.insert(
            "ix1".into(),
            Obj::Index(Index {
                table: "t1".into(),
                cols: vec![("c9".into(), false)],
                unique: false,
                hash: false,
                lower: false,
                partial: false,
            }),
        );
        assert_eq!(render(&s), "CREATE TABLE public.t1 (\n    c1 text\n);\n");
    }

    #[test]
    fn signatures_blank_numbers() {
        let f = fail("apply", "column \"c12\" of relation \"t3\" does not exist\nmore", "");
        assert_eq!(f.signature(), "apply: column \"c#\" of relation \"t#\" does not exist");
    }

    #[test]
    fn refusals_are_grouped_by_kind_and_change() {
        let f = fail(
            "plan",
            "unsupported changes: composite type public.ct3: attribute a4 cannot change type from text to integer while column public.t1.c2 uses the type",
            "",
        );
        assert_eq!(refusal(&f).as_deref(), Some("composite: attribute cannot change"));
        let f = fail("plan", "unsupported changes: enum public.e1: values ('a', 'b') cannot become ('a'): composite type uses it", "");
        assert_eq!(refusal(&f).as_deref(), Some("enum: values cannot become"));
        assert_eq!(refusal(&fail("apply", "unsupported changes: x", "")), None);
    }

    #[test]
    fn known_failures_match_their_issue_only() {
        let pair = (Schema::default(), Schema::default());
        let cast = fail(
            "apply",
            "cannot cast type bigint to timestamp with time zone",
            "ALTER TABLE t ALTER COLUMN c TYPE timestamptz USING c::timestamptz;",
        );
        assert_eq!(known_issue(&cast, &pair), Some("tinkworks/pgmig#250"));
        // Without `USING` the planner did not ask for a cast: not this issue.
        let plain = fail("apply", "cannot cast type bigint to timestamp with time zone", "ALTER TABLE t ALTER COLUMN c TYPE timestamptz;");
        assert_eq!(known_issue(&plain, &pair), None);
        // A cycle without a self-referencing foreign key is not #251.
        let cycle = fail("plan", "the changes depend on each other in a cycle: ALTER TABLE a ADD CONSTRAINT x", "");
        assert_eq!(known_issue(&cycle, &pair), None);
        let mut s = Schema::default();
        s.objs.insert(
            "t1".into(),
            Obj::Table(Table {
                schema: "public",
                cols: vec![],
                pk: None,
                uniques: vec![],
                checks: vec![],
                fks: vec![Fk { id: "fk1".into(), named: false, col: "c".into(), table: "t1".into(), on_delete: 0 }],
                partition: None,
                comment: None,
            }),
        );
        assert_eq!(known_issue(&cycle, &(s.clone(), Schema::default())), Some("tinkworks/pgmig#251"));
    }

    #[test]
    fn shrinking_removes_what_does_not_matter() {
        let (from, to) = generate(3);
        let cands = candidates(&(from.clone(), to.clone()));
        assert!(!cands.is_empty());
        assert!(cands.iter().all(|c| c != &(from.clone(), to.clone())));
    }
}
