//! Generated schema pairs: a seeded generator of a schema (`from`) and a copy of it with random edits
//! (`to`). For each pair: load `from` into a target and `to` into a shadow, diff, plan, apply the plan
//! to the target as the corpus does, inspect it again, and diff once more. Nothing may be left to
//! change, and the target must have `to`'s fingerprint. See `docs/GENERATED_PAIRS.md`.
//!
//! The pairs run as `SHARDS` tests (`generated::shard_N`, pair `i` in shard `i % SHARDS`).
//! `PGMIG_GEN_SEED` and `PGMIG_GEN_COUNT` choose the pairs (pair `i` has seed `PGMIG_GEN_SEED + i`, so
//! `PGMIG_GEN_SEED=<seed> PGMIG_GEN_COUNT=1` replays one); without them CI's fixed pairs run.
//! A failing pair is shrunk for up to `PGMIG_GEN_SHRINK_SECS` seconds.
//!
//! A failure that is an open bug listed in [`KNOWN`] is counted under its issue, and a plan the planner
//! refuses for a documented limit ([`LIMITS`]) is counted as refused: neither fails a run by hand, so it
//! reports new bugs only. CI's pairs were chosen to pass, or for such a refusal: there both fail.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use pgmig::{Model, PlanOptions, ShadowSpec, diff, diff_with_casts, fingerprint, inspect, plan_with};
use pgmig_model::canonical;
use pgmig_plan::Error;

use crate::support::{TestDb, backend_name, postgres_dsn, shadow};

/// The first seed of a run by hand without one (the issue that asked for the generator).
const DEFAULT_SEED: u64 = 226_000;
const DEFAULT_COUNT: u64 = 48;
/// The pairs CI runs: seeds whose pairs pass, chosen by `pick_ci_pairs` so that together they have
/// every kind of change ([`kinds`]) that random pairs often have. A change to the generator changes
/// what a seed means: pick again then.
const CI_SEEDS: &[u64] = &[
    226_109, 226_122, 226_188, 226_213, 226_219, 226_233, 226_260, 226_288, 226_341, 226_377, 226_410, 226_416, 226_424, 226_563, 226_686,
    226_725, 226_803, 226_926, 226_941, 226_948, 226_972, 227_028, 227_032, 227_037, 227_052, 227_054, 227_082, 227_098, 227_126, 227_154,
    227_218, 227_278, 227_351, 227_410, 227_413, 227_414, 227_494, 227_526, 227_536, 227_568, 227_640, 227_859, 227_910, 227_921,
];
/// One pair for each documented limit ([`LIMITS`]), also run by CI: the planner must refuse no other.
const CI_REFUSED_SEEDS: &[u64] = &[226_000, 226_214, 226_828, 227_867];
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
    materialized: bool,
    /// `security_barrier`; a plain view's only.
    barrier: bool,
    /// The table or view it reads.
    from: String,
    shape: Shape,
    cols: Vec<String>,
    filter: bool,
}

/// What a view selects.
#[derive(Clone, Debug, PartialEq)]
enum Shape {
    /// `View::cols`.
    Columns,
    /// `SELECT *`.
    Star,
    /// `View::cols`, each cast to text.
    Casts,
    /// The first of `View::cols`, and `count(*)`.
    Grouped,
    /// `View::cols`, and the first column of another table or view joined with it.
    Join { with: String, left: bool },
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

    /// The columns of a table or view as [`render`] writes it; `None` for a view it leaves out.
    fn columns(&self, key: &str) -> Option<Vec<String>> {
        let v = match self.objs.get(key)? {
            Obj::Table(t) => return Some(t.cols.iter().map(|c| c.name.clone()).collect()),
            Obj::View(v) => v,
            _ => return None,
        };
        let of = self.columns(&v.from)?;
        let mut cols: Vec<String> = Vec::new();
        for c in &v.cols {
            if of.contains(c) && !cols.contains(c) {
                cols.push(c.clone());
            }
        }
        let first = cols.first()?.clone();
        Some(match &v.shape {
            Shape::Columns | Shape::Casts => cols,
            Shape::Star => of,
            Shape::Grouped => vec![first, format!("n_{key}")],
            Shape::Join { with, .. } => {
                self.columns(with)?;
                cols.push(format!("j_{key}"));
                cols
            }
        })
    }

    /// The query of a view; `None` for a view that is left out, as what it reads is gone.
    fn query(&self, key: &str) -> Option<String> {
        let Some(Obj::View(v)) = self.objs.get(key) else { return None };
        let of = self.columns(&v.from)?;
        let mine = self.columns(key)?;
        let first = v.cols.iter().find(|c| of.contains(c))?;
        let name = |k: &str| match self.objs.get(k) {
            Some(Obj::Table(t)) => q(t.schema, k),
            Some(Obj::View(v)) => q(v.schema, k),
            _ => k.to_owned(),
        };
        let from = name(&v.from);
        let filter = |c: &str| if v.filter { format!(" WHERE {c} IS NOT NULL") } else { String::new() };
        Some(match &v.shape {
            Shape::Columns => format!("SELECT {} FROM {from}{}", mine.join(", "), filter(first)),
            Shape::Star => format!("SELECT * FROM {from}{}", filter(first)),
            Shape::Casts => {
                let casts: Vec<String> = mine.iter().map(|c| format!("{c}::text AS {c}")).collect();
                format!("SELECT {} FROM {from}{}", casts.join(", "), filter(first))
            }
            Shape::Grouped => format!("SELECT {first}, count(*) AS {} FROM {from}{} GROUP BY {first}", mine[1], filter(first)),
            Shape::Join { with, left } => {
                let theirs = self.columns(with)?.first()?.clone();
                let (last, cols) = mine.split_last()?;
                let cols: Vec<String> = cols.iter().map(|c| format!("a.{c}")).collect();
                let join = if *left { "LEFT JOIN" } else { "JOIN" };
                format!(
                    "SELECT {}, b.{theirs} AS {last} FROM {from} a {join} {} b ON a.{first}::text = b.{theirs}::text{}",
                    cols.join(", "),
                    name(with),
                    filter(&format!("a.{first}"))
                )
            }
        })
    }

    /// The views in the order they were made: one reads only what was there before it.
    fn views(&self) -> Vec<(&String, &View)> {
        let mut out: Vec<_> = self.objs.iter().filter_map(|(k, o)| if let Obj::View(v) = o { Some((k, v)) } else { None }).collect();
        out.sort_by_key(|(k, _)| (k.len(), *k));
        out
    }

    /// What the view `key` reads, through other views too.
    fn read_by(&self, key: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut next = vec![key.to_owned()];
        while let Some(k) = next.pop() {
            if let Some(Obj::View(v)) = self.objs.get(&k) {
                let with = if let Shape::Join { with, .. } = &v.shape { Some(with) } else { None };
                for r in [Some(&v.from), with].into_iter().flatten() {
                    if out.insert(r.clone()) {
                        next.push(r.clone());
                    }
                }
            }
        }
        out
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
                && let Some((tk, col)) = self.sequence_owner(sq)
            {
                self.line(&format!("ALTER SEQUENCE {} OWNED BY {}.{col};", q(sq.schema, k), q(sq.schema, tk)));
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
        for (k, v) in s.views() {
            if let Some(query) = s.query(k) {
                let (kind, with) = match (v.materialized, v.barrier) {
                    (true, _) => ("MATERIALIZED VIEW", ""),
                    (false, true) => ("VIEW", " WITH (security_barrier)"),
                    (false, false) => ("VIEW", ""),
                };
                self.line(&format!("CREATE {kind} {}{with} AS {query};", q(v.schema, k)));
            }
        }
        self.out
    }

    fn identity(c: &Column) -> Option<bool> {
        c.identity.filter(|_| matches!(c.ty, Ty::Int2 | Ty::Int4 | Ty::Int8))
    }

    /// The default a column renders with: none beside an identity, or when it doesn't fit the type.
    fn default(&self, c: &Column) -> Option<String> {
        if Self::identity(c).is_some() {
            return None;
        }
        let kind = self.ty(&c.ty).1;
        match c.default.as_ref()? {
            ColDefault::Literal(v) => Self::literal(&kind, *v),
            ColDefault::Next(seq) => match self.s.objs.get(seq) {
                Some(Obj::Sequence(sq)) if kind == Kind::Int => Some(format!("nextval('{}')", q(sq.schema, seq))),
                _ => None,
            },
        }
    }

    /// The table (by key) and column that own a sequence, when both exist and Postgres allows it.
    fn sequence_owner<'t>(&self, sq: &'t Sequence) -> Option<(&'t String, &'t String)> {
        let (tk, col) = sq.owned_by.as_ref()?;
        let t = self.s.table(tk)?;
        (t.schema == sq.schema && t.cols.iter().any(|c| &c.name == col)).then_some((tk, col))
    }

    fn table(&mut self, key: &str, t: &Table) {
        let name = q(t.schema, key);
        let mut items = Vec::new();
        for c in &t.cols {
            let mut sql = format!("{} {}", c.name, self.ty(&c.ty).0);
            if let Some(always) = Self::identity(c) {
                sql.push_str(if always { " GENERATED ALWAYS AS IDENTITY" } else { " GENERATED BY DEFAULT AS IDENTITY" });
            }
            if c.not_null {
                sql.push_str(" NOT NULL");
            }
            if let Some(d) = self.default(c) {
                let _ = write!(sql, " DEFAULT {d}");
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

    /// The schema and column a foreign key references, when it can.
    fn fk_target(&self, t: &Table, fk: &Fk) -> Option<(&'static str, String)> {
        let col = t.cols.iter().find(|c| c.name == fk.col)?;
        let (rcol, rty) = self.single_pk(&fk.table)?;
        let (ty, kind) = self.ty(&col.ty);
        let compatible = ty == rty || (kind == Kind::Int && ["smallint", "integer", "bigint"].contains(&rty.as_str()));
        compatible.then_some((self.s.table(&fk.table)?.schema, rcol))
    }

    fn foreign_keys(&mut self, key: &str, t: &Table) {
        for fk in &t.fks {
            let Some((rschema, rcol)) = self.fk_target(t, fk) else { continue };
            let name = if fk.named { format!(" CONSTRAINT {}", fk.id) } else { String::new() };
            let action = ["", " ON DELETE CASCADE", " ON DELETE SET NULL", " ON DELETE RESTRICT"][usize::from(fk.on_delete % 4)];
            self.line(&format!(
                "ALTER TABLE {} ADD{name} FOREIGN KEY ({}) REFERENCES {} ({rcol}){action};",
                q(t.schema, key),
                fk.col,
                q(rschema, &fk.table)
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
// Which kinds of change a pair has, to choose CI's pairs by and to check what the edits do.

/// What a schema renders to, as facts: `(kind, id)` to the id of the object the fact is about and a
/// value. References that are left out when rendering are left out here too.
type Facts = BTreeMap<(&'static str, String), (Option<(&'static str, String)>, String)>;

fn facts(s: &Schema) -> Facts {
    let r = Render { s, out: String::new() };
    let mut out = Facts::new();
    let mut put = |kind, id: String, of: Option<(&'static str, String)>, value: String| {
        out.insert((kind, id), (of, value));
    };
    for (k, o) in &s.objs {
        let (kind, parts): (&'static str, Vec<(&'static str, String)>) = match o {
            Obj::Enum { labels, .. } => ("enum", vec![("enum values", labels.join(" "))]),
            Obj::Domain(d) => {
                let mut v = vec![("domain base", r.ty(&d.base).0)];
                v.extend(d.not_null.then(|| ("domain not null", String::new())));
                v.extend(d.default.and_then(|v| Render::literal(&r.ty(&d.base).1, v)).map(|v| ("domain default", v)));
                v.extend(d.check.map(|c| ("domain check", Render::check_expr("VALUE", &r.ty(&d.base).1, c))));
                ("domain", v)
            }
            Obj::Composite { attrs, .. } => {
                for (a, ty) in r.composite_attrs(attrs) {
                    put("attribute", format!("{k}.{a}"), Some(("composite", k.clone())), String::new());
                    put("attribute type", format!("{k}.{a}"), Some(("attribute", format!("{k}.{a}"))), ty);
                }
                ("composite", vec![])
            }
            Obj::Sequence(sq) => {
                let mut v = vec![
                    ("sequence type", r.ty(&sq.ty).0),
                    ("sequence start", sq.start.to_string()),
                    ("sequence increment", sq.increment.to_string()),
                    ("sequence cache", sq.cache.to_string()),
                ];
                v.extend(sq.cycle.then(|| ("sequence cycle", String::new())));
                v.extend(r.sequence_owner(sq).map(|(t, c)| ("sequence owner", format!("{t}.{c}"))));
                ("sequence", v)
            }
            Obj::Function(f) => {
                let mut v = vec![
                    ("function body", f.body.to_string()),
                    ("function volatility", (f.volatility % 3).to_string()),
                    ("function argument", r.ty(&f.arg).0),
                    ("function result", r.ty(&f.ret).0),
                ];
                v.extend(f.strict.then(|| ("function strict", String::new())));
                ("function", v)
            }
            Obj::Index(ix) => {
                let mut one = Render { s, out: String::new() };
                one.index(k, ix);
                if one.out.is_empty() {
                    continue;
                }
                let mut v = vec![("index columns", ix.cols.iter().map(|c| c.0.as_str()).collect::<Vec<_>>().join(" "))];
                for (part, sql) in
                    [("index unique", " UNIQUE "), ("index partial", " WHERE "), ("index expression", "lower("), ("index desc", " DESC")]
                {
                    v.extend(one.out.contains(sql).then(|| (part, String::new())));
                }
                ("index", v)
            }
            Obj::View(w) => {
                let Some(cols) = s.columns(k) else { continue };
                let shape = match &w.shape {
                    Shape::Columns => "columns",
                    Shape::Star => "star",
                    Shape::Casts => "casts",
                    Shape::Grouped => "grouped",
                    Shape::Join { left: false, .. } => "join",
                    Shape::Join { left: true, .. } => "left join",
                };
                let mut v = vec![("view columns", cols.join(" ")), ("view shape", shape.to_owned())];
                v.extend(w.filter.then(|| ("view filter", String::new())));
                v.extend((w.barrier && !w.materialized).then(|| ("view option", String::new())));
                (if w.materialized { "materialized view" } else { "view" }, v)
            }
            Obj::Table(t) => {
                table_facts(&r, k, t, &mut put);
                ("table", t.comment.iter().map(|c| ("table comment", c.to_string())).collect())
            }
        };
        put(kind, k.clone(), None, String::new());
        for (part, value) in parts {
            put(part, k.clone(), Some((kind, k.clone())), value);
        }
        if let Some(schema) = o.clone().schema_mut() {
            put("schema of an object", k.clone(), Some((kind, k.clone())), (*schema).to_owned());
        }
    }
    out
}

fn table_facts(r: &Render<'_>, k: &str, t: &Table, put: &mut impl FnMut(&'static str, String, Option<(&'static str, String)>, String)) {
    let table = Some(("table", k.to_owned()));
    let part = r.partition_key(t);
    let key = t.pk.as_ref().and_then(|pk| r.key_cols(t, &pk.cols));
    for c in &t.cols {
        let id = format!("{k}.{}", c.name);
        let col = Some(("column", id.clone()));
        put("column", id.clone(), table.clone(), String::new());
        put("column type", id.clone(), col.clone(), r.ty(&c.ty).0);
        let identity = Render::identity(c);
        if c.not_null || identity.is_some() || key.iter().flatten().any(|n| n == &c.name) {
            put("not null", id.clone(), col.clone(), String::new());
        }
        if let Some(d) = r.default(c) {
            put("default", id.clone(), col.clone(), d);
        }
        if let Some(always) = identity {
            put("identity", id.clone(), col.clone(), always.to_string());
        }
        if let Some(v) = c.comment {
            put("column comment", id, col, v.to_string());
        }
    }
    if let Some(cols) = key {
        put("primary key", k.to_owned(), table.clone(), cols.join(" "));
    }
    for u in &t.uniques {
        if let Some(cols) = r.key_cols(t, &u.cols) {
            put("unique", u.id.clone(), table.clone(), cols.join(" "));
        }
    }
    for c in &t.checks {
        if let Some(kind) = r.col_kind(t, &c.col) {
            put("check", c.id.clone(), table.clone(), Render::check_expr(&c.col, &kind, c.variant));
        }
    }
    for fk in &t.fks {
        if r.fk_target(t, fk).is_some() {
            put("foreign key", fk.id.clone(), table.clone(), format!("{}", fk.on_delete % 4));
        }
    }
    if let Some(p) = part {
        put("partitioning", k.to_owned(), table, format!("{:?} {}", p.kind, p.key));
        for x in &p.parts {
            put("partition", x.name.clone(), Some(("partitioning", k.to_owned())), format!("{:?}", x.bound));
        }
    }
}

/// The kinds of change between the two sides: a kind of fact and whether it is added, dropped or
/// changed. Facts of an object only one side has are left out: they come and go with it. Then some
/// changes that depend on each other, and plan options that change how a change is made.
fn kinds(pair: &(Schema, Schema), opts: &PlanOptions) -> BTreeSet<String> {
    let (a, b) = (facts(&pair.0), facts(&pair.1));
    let mut out = BTreeSet::new();
    let mut add = |on: bool, what: &str| {
        if on {
            out.insert(what.to_owned());
        }
    };
    let gone = |kind, id: &str| a.contains_key(&(kind, id.to_owned())) && !b.contains_key(&(kind, id.to_owned()));
    let new = |kind, id: &str| b.contains_key(&(kind, id.to_owned())) && !a.contains_key(&(kind, id.to_owned()));
    let changed = |kind, id: &str| {
        let key = (kind, id.to_owned());
        a.get(&key).zip(b.get(&key)).is_some_and(|(x, y)| x.1 != y.1)
    };
    for key in a.keys().chain(b.keys()) {
        let (kind, id) = (key.0, key.1.as_str());
        let of = a.get(key).or(b.get(key)).and_then(|f| f.0.clone());
        if of.is_some_and(|of| !a.contains_key(&of) || !b.contains_key(&of)) {
            continue;
        }
        add(gone(kind, id), &format!("{kind} dropped"));
        add(new(kind, id), &format!("{kind} added"));
        add(changed(kind, id), &format!("{kind} changed"));
        if let (Some(Obj::Enum { labels: old, .. }), Some(Obj::Enum { labels: new, .. })) = (pair.0.objs.get(id), pair.1.objs.get(id))
            && kind == "enum values"
        {
            let kept = old.iter().filter(|l| new.contains(l)).count();
            add(kept < old.len() && new.len() < old.len(), "enum value dropped");
            add(kept < old.len() && new.len() == old.len(), "enum value renamed");
            add(kept == old.len() && new.len() > old.len() && new.last() == old.last(), "enum value added before another");
        }
        if kind == "column type" && changed(kind, id) {
            add(gone("default", id) || new("default", id) || changed("default", id), "column type and default changed");
        }
        add(kind == "not null" && new(kind, id) && opts.set_not_null_via_check, "not null added through a check");
        add(kind == "index" && new(kind, id) && opts.concurrent_indexes, "index added concurrently");
        add(kind == "index" && gone(kind, id) && opts.concurrent_indexes, "index dropped concurrently");
        add(["check", "foreign key"].contains(&kind) && new(kind, id) && opts.not_valid_constraints, "constraint added not valid");
    }
    for (k, o) in &pair.0.objs {
        match o {
            Obj::View(v) => {
                let dropped = |k: &str| ["table", "view", "materialized view"].iter().any(|kind| gone(kind, k));
                add(dropped(k) && gone("table", &v.from), "view dropped with its table");
                add(dropped(k) && dropped(&v.from) && !gone("table", &v.from), "view dropped with the view it reads");
            }
            Obj::Sequence(q) => {
                if let Some((t, c)) = (Render { s: &pair.0, out: String::new() }).sequence_owner(q) {
                    let lost = if gone("table", t) {
                        "table"
                    } else if gone("column", &format!("{t}.{c}")) {
                        "column"
                    } else {
                        continue;
                    };
                    add(true, &format!("{lost} dropped, sequence it owns {}", if gone("sequence", k) { "too" } else { "kept" }));
                }
            }
            _ => {}
        }
    }
    for (s, there, what) in [(&pair.0, &gone as &dyn Fn(&'static str, &str) -> bool, "dropped"), (&pair.1, &new, "added")] {
        for o in s.objs.values() {
            let Obj::Table(t) = o else { continue };
            for fk in &t.fks {
                let key = there("primary key", &fk.table) && !there("table", &fk.table);
                add(there("foreign key", &fk.id) && key, &format!("foreign key {what} with the key it references"));
            }
        }
    }
    out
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
        let identity = (matches!(ty, Ty::Int4 | Ty::Int8) && self.rng.chance(20)).then(|| self.rng.chance(50));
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

    /// A column to own a sequence of schema `schema`: Postgres wants the table in the same one.
    fn owner(&mut self, s: &Schema, schema: &str) -> Option<(String, String)> {
        let tables: Vec<String> = s.tables().into_iter().filter(|k| s.table(k).is_some_and(|t| t.schema == schema)).collect();
        let tk = self.rng.pick(&tables)?;
        let c = self.rng.pick(&s.table(&tk)?.cols)?;
        Some((tk, c.name))
    }

    /// Give some of the sequences an owner, and half of those columns the sequence as their default,
    /// as `serial` does. Called once the tables exist.
    fn own_sequences(&mut self, s: &mut Schema) {
        for k in s.keys_where(|o| matches!(o, Obj::Sequence(_))) {
            let Some(Obj::Sequence(mut q)) = s.objs.get(&k).cloned() else { continue };
            if !self.rng.chance(60) {
                continue;
            }
            q.owned_by = self.owner(s, q.schema);
            if let Some((tk, col)) = &q.owned_by
                && self.rng.chance(50)
                && let Some(Obj::Table(t)) = s.objs.get_mut(tk)
                && let Some(c) = t.cols.iter_mut().find(|c| &c.name == col)
            {
                c.default = Some(ColDefault::Next(k.clone()));
            }
            s.objs.insert(k, Obj::Sequence(q));
        }
    }

    /// After an edit: a sequence whose owner is gone goes too, half the time. Otherwise the plan has to
    /// free it from the column first, or Postgres drops it with the column.
    fn drop_orphans(&mut self, s: &mut Schema) {
        for k in s.keys_where(|o| matches!(o, Obj::Sequence(_))) {
            let Some(Obj::Sequence(q)) = s.objs.get_mut(&k) else { continue };
            let Some((tk, col)) = q.owned_by.clone() else { continue };
            if s.table(&tk).is_some_and(|t| t.cols.iter().any(|c| c.name == col)) {
                continue;
            }
            if self.rng.chance(50) {
                s.objs.remove(&k);
            } else if let Some(Obj::Sequence(q)) = s.objs.get_mut(&k) {
                q.owned_by = None;
            }
        }
    }

    fn sequence(&mut self) -> Sequence {
        Sequence {
            schema: self.schema_name(),
            ty: self.rng.pick(&[Ty::Int2, Ty::Int4, Ty::Int8]).unwrap_or(Ty::Int8),
            start: self.rng.small() + 1,
            increment: self.rng.small() + 1,
            cache: self.rng.small() + 1,
            cycle: self.rng.chance(35),
            owned_by: None,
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
        let from = self.relation(s)?;
        let cols = self.view_cols(s, &from)?;
        let shape = self.shape(s);
        Some(View {
            schema: self.schema_name(),
            materialized: self.rng.chance(20),
            barrier: self.rng.chance(20),
            from,
            shape,
            cols,
            filter: self.rng.chance(30),
        })
    }

    /// A table, or in a third of the cases a view if there is one.
    fn relation(&mut self, s: &Schema) -> Option<String> {
        let views: Vec<String> = s.views().into_iter().map(|(k, _)| k.clone()).filter(|k| s.columns(k).is_some()).collect();
        if self.rng.chance(33)
            && let Some(v) = self.rng.pick(&views)
        {
            return Some(v);
        }
        self.rng.pick(&s.tables())
    }

    fn view_cols(&mut self, s: &Schema, from: &str) -> Option<Vec<String>> {
        let of = s.columns(from)?;
        Some((0..self.rng.range(1, 3)).filter_map(|_| self.rng.pick(&of)).collect())
    }

    fn shape(&mut self, s: &Schema) -> Shape {
        match self.rng.below(8) {
            0 => Shape::Star,
            1 => Shape::Casts,
            2 => Shape::Grouped,
            3 | 4 => match self.relation(s) {
                Some(with) => Shape::Join { with, left: self.rng.chance(50) },
                None => Shape::Columns,
            },
            _ => Shape::Columns,
        }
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
            let q = self.sequence();
            self.insert(&mut s, "s", Obj::Sequence(q));
        }
        for _ in 0..self.rng.range(1, 4) {
            let t = self.table(&s);
            self.insert(&mut s, "t", Obj::Table(t));
        }
        self.own_sequences(&mut s);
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
        for chance in [35, 50, 50] {
            if !self.rng.chance(chance) {
                break;
            }
            if let Some(v) = self.view(&s) {
                self.insert(&mut s, "v", Obj::View(v));
            }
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
                        let mut q = self.sequence();
                        if self.rng.chance(30) {
                            q.owned_by = self.owner(s, q.schema);
                        }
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
                self.drop_orphans(s);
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
                self.drop_orphans(s);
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
                // Often a column that owns a sequence, which the plan has to keep or let go with it.
                let owns = |c: &Column| {
                    s.objs.values().any(|o| matches!(o, Obj::Sequence(q) if q.owned_by.as_ref().is_some_and(|(_, col)| col == &c.name)))
                };
                let owners: Vec<usize> = (0..n).filter(|i| owns(&t.cols[*i])).collect();
                let i = match self.rng.pick(&owners) {
                    Some(i) if self.rng.chance(50) => i,
                    _ => self.rng.below(n),
                };
                t.cols.remove(i);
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
            5 | 13 if n > 0 => {
                // Mostly an identity column when there is one: few columns are.
                let ids: Vec<usize> = (0..n).filter(|i| t.cols[*i].identity.is_some()).collect();
                let i = match self.rng.pick(&ids) {
                    Some(i) if self.rng.chance(70) => i,
                    _ => self.rng.below(n),
                };
                t.cols[i].identity = match t.cols[i].identity {
                    Some(always) if self.rng.chance(60) => Some(!always),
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
            Obj::Sequence(q) => match self.rng.below(8) {
                0 => q.start = self.rng.small() + 1,
                1 => q.increment = self.rng.small() + 1,
                2 => q.cache = self.rng.small() + 1,
                3 => q.cycle = !q.cycle,
                4 => q.ty = self.rng.pick(&[Ty::Int2, Ty::Int4, Ty::Int8]).unwrap_or(Ty::Int8),
                _ => {
                    q.owned_by = match q.owned_by {
                        Some(_) if self.rng.chance(50) => None,
                        _ => self.owner(s, q.schema),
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
            Obj::View(v) => match self.rng.below(5) {
                0 => v.filter = !v.filter,
                1 => v.barrier = !v.barrier,
                2 => {
                    // A view it could read may read it.
                    let tables = Schema {
                        objs: s.objs.iter().filter(|(_, o)| matches!(o, Obj::Table(_))).map(|(k, o)| (k.clone(), o.clone())).collect(),
                    };
                    v.shape = self.shape(&tables);
                }
                _ => {
                    let Some(cols) = self.view_cols(s, &v.from) else { return false };
                    v.cols = cols;
                }
            },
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
    // A dependent of a column whose type changes (here a view) is not dropped and recreated, nor is one of
    // a view that is, or a materialized view of an enum that is; and the cycle of a view that is replaced
    // while an enum its columns use is recreated.
    Known {
        issue: "tinkworks/pgmig#45",
        on: On::Both,
        matches: |f, pair| {
            f.detail.starts_with("cannot alter type of a column used by a view or rule")
                || view_stays_in_the_way(f, pair)
                || cycle(f).is_some_and(|c| c.contains("CREATE OR REPLACE VIEW ") && c.contains("_pgmig_new AS ENUM "))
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
    Known { issue: "tinkworks/pgmig#251", on: On::Both, matches: |f, pair| cycle(f).is_some_and(|c| self_fk_cycle(c, pair)) },
    // A constraint dropped from a partitioned table stays on its partitions (fixed in pgmem 0.2.1).
    Known { issue: "tinkworks/pgmem#337", on: On::Pgmem, matches: stays_on_partitions },
    // `DROP IDENTITY` on a partitioned table does not reach its partitions.
    Known {
        issue: "tinkworks/pgmem#473",
        on: On::Pgmem,
        matches: |f, pair| {
            (f.stage == "left to change" || (f.stage == "apply" && f.detail.starts_with("identity column type must be ")))
                && alters_partitioned(f, pair, "ALTER COLUMN")
                && f.plan.contains(" DROP IDENTITY")
        },
    },
    // `OWNED BY` an identity column records the sequence as the identity's own (`pg_depend.deptype`
    // `i`, not `a`), so inspecting that side misses it: the plan creates or drops a sequence that both
    // sides have.
    Known {
        issue: "tinkworks/pgmem#477",
        on: On::Pgmem,
        matches: |f, pair| {
            matches!(f.stage, "apply" | "left to change")
                && pair.0.objs.iter().any(|(k, o)| {
                    let (Obj::Sequence(a), Some(Obj::Sequence(b))) = (o, pair.1.objs.get(k)) else { return false };
                    let planned = |what: &str| f.plan.lines().any(|l| l.starts_with(what) && l.contains(&format!(" {}", q(a.schema, k))));
                    a.schema == b.schema
                        && ((owned_by_identity(&pair.0, a) && planned("CREATE SEQUENCE "))
                            || (owned_by_identity(&pair.1, b) && planned("DROP SEQUENCE ")))
                })
        },
    },
    // A doubled quote earlier in a batch makes `ON ONLY <table>` a syntax error, and the `WITH DATA` of a
    // materialized view.
    Known {
        issue: "tinkworks/pgmem#475",
        on: On::Pgmem,
        matches: |f, _| {
            f.stage == "apply"
                && f.detail.starts_with("syntax error at or near")
                && f.detail.contains("''")
                && (f.detail.contains(" ON ONLY ")
                    || (f.detail.starts_with("syntax error at or near \"WITH\"") && f.detail.contains("CREATE MATERIALIZED VIEW ")))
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

fn owned_by_identity(s: &Schema, sq: &Sequence) -> bool {
    let owner = Render { s, out: String::new() }.sequence_owner(sq);
    owner.and_then(|(t, c)| s.table(t)?.cols.iter().find(|x| &x.name == c)).is_some_and(|c| Render::identity(c).is_some())
}

/// Whether the plan drops a view that another view of `from` reads and leaves that one alone (with
/// `CASCADE` it is gone then) or only replaces it (a cycle), or recreates an enum in a schema with a
/// materialized view.
fn view_stays_in_the_way(f: &Failure, pair: &(Schema, Schema)) -> bool {
    let views = pair.0.views();
    let plan = cycle(f).map_or_else(|| f.plan.clone(), |c| c.replace("; ", "\n"));
    let dropped = |k: &str, v: &View| {
        let name = q(v.schema, k);
        plan.lines().any(|l| {
            l.starts_with("DROP ")
                && l.contains("VIEW ")
                && l.trim_end_matches(';').trim_end_matches(" CASCADE").ends_with(&format!(" {name}"))
        })
    };
    // The views the plan drops and forgot what reads them, by key.
    let forgot = |wanted: &str| {
        views.iter().any(|(k, v)| {
            (wanted.is_empty() || *k == wanted)
                && dropped(k, v)
                && views.iter().any(|(reader, r)| pair.0.read_by(reader).contains(*k) && !dropped(reader, r))
        })
    };
    let first = f.detail.lines().next().unwrap_or("");
    match f.stage {
        "plan" => cycle(f).is_some() && plan.contains("CREATE OR REPLACE VIEW ") && forgot(""),
        "left to change" => {
            plan.contains(" CASCADE;") && first.split(", ").all(|c| ["CreateView", "CreateMaterializedView"].contains(&c)) && forgot("")
        }
        "apply" if first.contains(" because other objects depend on it") => {
            let view = first.strip_prefix("cannot drop view ").or_else(|| first.strip_prefix("cannot drop materialized view "));
            match view.and_then(|l| l.split_whitespace().next()) {
                Some(name) => forgot(name.rsplit('.').next().unwrap_or(name)),
                None => {
                    first.starts_with("cannot drop type ")
                        && plan.contains("_pgmig_new RENAME TO ")
                        && views.iter().any(|(_, v)| v.materialized)
                }
            }
        }
        _ => false,
    }
}

/// The statements of the cycle a plan failed with.
fn cycle(f: &Failure) -> Option<&str> {
    f.detail.strip_prefix("the changes depend on each other in a cycle: ").filter(|_| f.stage == "plan")
}

/// Whether a cycle is constraints of one table, all added or all dropped, and the table has a foreign
/// key to itself (that is among those added).
fn self_fk_cycle(statements: &str, pair: &(Schema, Schema)) -> bool {
    let steps: Vec<Vec<&str>> = statements.split("; ").map(|s| s.split_whitespace().take(5).collect()).collect();
    let [first, others @ ..] = steps.as_slice() else { return false };
    let ["ALTER", "TABLE", table, what @ ("ADD" | "DROP"), "CONSTRAINT"] = first.as_slice() else { return false };
    let references_itself = |s: &Schema| {
        s.objs.iter().any(|(k, o)| matches!(o, Obj::Table(t) if q(t.schema, k) == *table && t.fks.iter().any(|fk| &fk.table == k)))
    };
    !others.is_empty()
        && others.iter().all(|o| o == first)
        && (*what == "DROP" || statements.contains(&format!(" REFERENCES {table}(")))
        && (references_itself(&pair.0) || references_itself(&pair.1))
}

/// Whether what failed is a constraint that stayed on partitions after the plan dropped it from their
/// table: it is all that is left to change, or a later statement of the unit runs into it.
fn stays_on_partitions(f: &Failure, pair: &(Schema, Schema)) -> bool {
    if !alters_partitioned(f, pair, "DROP CONSTRAINT") {
        return false;
    }
    let first = f.detail.lines().next().unwrap_or("");
    match f.stage {
        "left to change" => {
            let partitions = partitions(&pair.1);
            let mut drops = f.detail.lines().skip(1).take_while(|l| !l.starts_with('[')).peekable();
            drops.peek().is_some()
                && drops.all(|l| {
                    let table = l.strip_prefix("ALTER TABLE ").and_then(|l| l.split_once(" DROP CONSTRAINT ")).map(|(t, _)| t);
                    table.is_some_and(|t| partitions.iter().any(|p| p == t))
                })
        }
        "apply" if first.contains(" is in a primary key ") => true,
        // A check that stayed doesn't fit the column's new type.
        "apply" if first.ends_with("(SQLSTATE 42883)") || first.ends_with("(SQLSTATE 22P02)") => pair.0.objs.iter().any(|(k, o)| {
            matches!(o, Obj::Table(t) if t.partition.is_some() && !t.checks.is_empty()
                && f.plan.contains(&format!("ALTER TABLE {} DROP CONSTRAINT ", q(t.schema, k)))
                && f.plan.lines().any(|l| l.starts_with(&format!("ALTER TABLE {} ALTER COLUMN ", q(t.schema, k))) && l.contains(" TYPE ")))
        }),
        "apply" if first.ends_with(" already exists (SQLSTATE 42710)") || first.starts_with("multiple primary keys for table ") => {
            partitions(&pair.0).iter().any(|p| {
                let name = p.split_once('.').map_or(p.as_str(), |(_, n)| n);
                first.contains(&format!("relation \"{name}\"")) || first.contains(&format!("table \"{name}\""))
            })
        }
        // The object that cannot be dropped, after the constraint was dropped from the table.
        "apply" if first.starts_with("cannot drop ") && first.contains("because other objects depend on it") => {
            let object = first.split_whitespace().nth(3).unwrap_or("");
            let drops = |l: &&str| l.contains("DROP ");
            let failing = |l: &str| l.contains(object);
            f.detail.lines().filter(drops).take_while(|l| !failing(l)).any(|l| {
                let table = l.strip_prefix("ALTER TABLE ").and_then(|l| l.split_once(" DROP CONSTRAINT ")).map(|(t, _)| t);
                table.is_some_and(|t| {
                    pair.0.objs.iter().any(|(k, o)| matches!(o, Obj::Table(x) if x.partition.is_some() && q(x.schema, k) == t))
                })
            })
        }
        _ => false,
    }
}

/// The partitions of a schema's tables, with their schema.
fn partitions(s: &Schema) -> Vec<String> {
    let of = |o: &Obj| match o {
        Obj::Table(t) => t.partition.iter().flat_map(|p| p.parts.iter().map(|x| q(t.schema, &x.name))).collect(),
        _ => Vec::new(),
    };
    s.objs.values().flat_map(of).collect()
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

/// The planner's documented limits: what a reason to refuse a plan starts with (the object's kind,
/// then what it says after the name), and the change of the pair it answers.
const LIMITS: &[(&str, &str, &str)] = &[
    ("composite type", "attribute ", "attribute type changed"),
    ("domain", "the base type cannot change from ", "domain base changed"),
    ("enum", "values (", "enum values changed"),
    ("table", "the partitioning cannot change from ", "partitioning"),
];

/// The documented limits a plan was refused for, or `None` when any of its reasons is another one or
/// the pair has no such change: then the refusal is a failure like any other.
fn refusal(f: &Failure, pair: &(Schema, Schema)) -> Option<BTreeSet<&'static str>> {
    let kinds = kinds(pair, &PlanOptions::default());
    let limit = |reason: &String| {
        let (object, what) = reason.split_once(": ")?;
        let (kind, _name) = object.rsplit_once(' ')?;
        LIMITS
            .iter()
            .find(|(k, starts, change)| *k == kind && what.starts_with(starts) && kinds.iter().any(|c| c.starts_with(change)))
            .map(|(k, _, _)| *k)
    };
    if f.refused.is_empty() { None } else { f.refused.iter().map(limit).collect() }
}

// ---------------------------------------------------------------------------------------------
// The round trip.

#[derive(Debug)]
struct Failure {
    stage: &'static str,
    detail: String,
    plan: String,
    /// The reasons of a plan the planner refuses (`unsupported changes`).
    refused: Vec<String>,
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
    Failure { stage, detail: detail.to_string(), plan: plan.to_owned(), refused: Vec::new() }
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
    // As `schema diff` compares views on this backend.
    let spec = postgres_dsn().map_or(ShadowSpec::Pgmem, ShadowSpec::Postgres);
    let same = |from: &Model| pgmig::same_views(from, &b, &b, &spec);
    let changes = diff_with_casts(&a, &same(&a).map_err(|e| fail("compare views", e, ""))?.to, sh.conn());
    let planned = plan_with(&changes, opts).map_err(|e| {
        let refused = if let Error::Unsupported(reasons) = &e { reasons.clone() } else { Vec::new() };
        Failure { refused, ..fail("plan", e, "") }
    })?;
    let sql = planned.to_sql();
    for unit in planned.units() {
        let script = planned.unit_sql(&unit);
        let script = if unit.transactional { format!("BEGIN;\n{script}COMMIT;") } else { script };
        if let Err(e) = conn.batch(&script) {
            return Err(fail("apply", format!("{e}\n-- in the unit\n{script}"), &sql));
        }
    }
    let applied = inspect(&mut conn).map_err(|e| fail("inspect after apply", e, &sql))?;
    let b = same(&applied).map_err(|e| fail("compare views", e, &sql))?.to;
    let left = diff(&applied, &b);
    if !left.is_empty() {
        let again = plan_with(&left, &PlanOptions::default()).map(|p| p.to_sql()).unwrap_or_default();
        let kinds: Vec<String> = left.iter().map(|c| format!("{c:?}").split(['(', ' ', '{']).next().unwrap_or("").to_owned()).collect();
        return Err(fail("left to change", format!("{}\n{again}{left:#?}", kinds.join(", ")), &sql));
    }
    match fingerprint_difference(&applied, &b) {
        Some(detail) => Err(fail("fingerprint", detail, &sql)),
        None => Ok(()),
    }
}

/// How two models' fingerprints differ. The first line, which is the failure's signature, names the
/// kinds of object only: with the hashes in it no smaller pair would fail the same way.
fn fingerprint_difference(applied: &Model, to: &Model) -> Option<String> {
    let (fa, fb) = (fingerprint(applied), fingerprint(to));
    if fa == fb {
        return None;
    }
    let (ca, cb) = (canonical(applied), canonical(to));
    let (la, lb): (BTreeSet<&str>, BTreeSet<&str>) = (ca.lines().collect(), cb.lines().collect());
    let kinds: BTreeSet<&str> = la.symmetric_difference(&lb).filter_map(|l| l.split_whitespace().next()).collect();
    let mut detail = format!("differs in: {}\nafter apply {fa}, to {fb}", kinds.into_iter().collect::<Vec<_>>().join(", "));
    for (side, lines) in [("after apply", la.difference(&lb)), ("to", lb.difference(&la))] {
        lines.for_each(|l| _ = write!(detail, "\n  {side}: {l}"));
    }
    Some(detail)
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
                    .chain([
                        "(partition)".to_owned(),
                        "(comments)".to_owned(),
                        "(defaults)".to_owned(),
                        "(not null)".to_owned(),
                        "(identity)".to_owned(),
                    ])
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
        "(identity)" => t.cols.iter_mut().for_each(|c| c.identity = None),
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
    seeds: Vec<u64>,
    /// CI's pairs, which were chosen to pass: a known failure or another refusal is new there.
    fixed: bool,
    shrink: Duration,
}

fn env_u64(name: &str) -> Option<u64> {
    let v = std::env::var(name).ok().filter(|v| !v.is_empty())?;
    Some(v.trim().parse().unwrap_or_else(|_| panic!("{name}={v}: expected a non-negative integer")))
}

impl Config {
    fn from_env() -> Config {
        let (seed, count) = (env_u64("PGMIG_GEN_SEED"), env_u64("PGMIG_GEN_COUNT"));
        let fixed = seed.is_none() && count.is_none();
        let first = seed.unwrap_or(DEFAULT_SEED);
        Config {
            seeds: if fixed {
                [CI_SEEDS, CI_REFUSED_SEEDS].concat()
            } else {
                (0..count.unwrap_or(DEFAULT_COUNT)).map(|i| first.wrapping_add(i)).collect()
            },
            fixed,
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
    let mut refused = BTreeMap::<String, Vec<u64>>::new();
    // Failures by signature: the seeds, and the report of the first (shrunk when cheap).
    let mut failures: BTreeMap<String, (Vec<u64>, String)> = BTreeMap::new();
    let of_shard = (0..SHARDS).cycle().zip(&cfg.seeds).filter(|(s, _)| *s == shard);
    for seed in of_shard.map(|(_, seed)| *seed) {
        let pair = generate(seed);
        let opts = options(seed);
        let f = match check(&pair, &opts) {
            Ok(()) => {
                passed += 1;
                continue;
            }
            Err(f) => f,
        };
        if let Some(issue) = known_issue(&f, &pair).filter(|_| !cfg.fixed) {
            known.entry(issue).or_default().push(seed);
            continue;
        }
        if let Some(limits) = refusal(&f, &pair).filter(|_| !cfg.fixed || CI_REFUSED_SEEDS.contains(&seed)) {
            let limits = limits.into_iter().collect::<Vec<_>>().join(", ");
            refused.entry(limits).or_default().push(seed);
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
        "generated pairs, shard {shard}/{SHARDS} on {}: {} of {} pairs{}: {passed} passed, {} known, {} refused, {failed} failed, in {:.1?}",
        backend_name(),
        cfg.seeds.iter().skip(usize::try_from(shard).unwrap_or(0)).step_by(usize::try_from(SHARDS).unwrap_or(1)).count(),
        cfg.seeds.len(),
        if cfg.fixed { " (CI's)" } else { "" },
        known.values().map(Vec::len).sum::<usize>(),
        refused.values().map(Vec::len).sum::<usize>(),
        started.elapsed()
    );
    for (issue, seeds) in &known {
        let shown: Vec<String> = seeds.iter().take(5).map(u64::to_string).collect();
        println!("  known {issue}: {} (seeds {})", seeds.len(), shown.join(" "));
    }
    for (why, seeds) in &refused {
        println!("  refused {} x {why}", seeds.len());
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

/// How many random pairs [`CI_SEEDS`] are chosen from and measured against, and in how many of those a kind of change
/// must be for CI's pairs to need it.
const SAMPLE: u64 = 2_000;
const OFTEN: usize = 2;

/// The kinds of change of a pair, by seed.
fn kinds_of(seed: u64) -> BTreeSet<String> {
    kinds(&generate(seed), &options(seed))
}

/// The kinds of change that are often in random pairs.
fn often() -> BTreeSet<String> {
    let mut n = BTreeMap::<String, usize>::new();
    for k in (0..SAMPLE).flat_map(|i| kinds_of(DEFAULT_SEED + i)) {
        *n.entry(k).or_default() += 1;
    }
    n.into_iter().filter(|(_, n)| *n >= OFTEN).map(|(k, _)| k).collect()
}

/// Choose [`CI_SEEDS`] and [`CI_REFUSED_SEEDS`] again, after a change to the generator: from the sample,
/// take the pair that adds most for its size, if it passes, until there are 44, then the first pair
/// refused for each limit. A kind of change counts for up to three pairs, and by far the most the first
/// time: 44 pairs are few for all the kinds.
#[test]
#[ignore = "run by hand after a change to the generator"]
fn pick_ci_pairs() {
    let often = often();
    let sample = || (0..SAMPLE).map(|i| DEFAULT_SEED + i);
    let mut pool: Vec<(u64, usize, BTreeSet<String>)> = sample()
        // Postgres refuses to drop a partition of a table a foreign key references, and pgmem drops it
        // (tinkworks/pgmig#254).
        .filter(|seed| {
            let (from, to) = generate(*seed);
            let foreign_keys = from
                .objs
                .values()
                .any(|o| matches!(o, Obj::Table(t) if t.fks.iter().any(|fk| from.table(&fk.table).is_some_and(|t| t.partition.is_some()))));
            !foreign_keys || partitions(&from).iter().all(|p| partitions(&to).contains(p))
        })
        .map(|seed| (seed, render(&generate(seed).1).len() + 400, kinds_of(seed)))
        .collect();
    let mut have = BTreeMap::<String, usize>::new();
    let mut picked = Vec::new();
    while picked.len() < 44 && !pool.is_empty() {
        let worth = |k: &String| [5000, 90, 30].get(have.get(k).copied().unwrap_or(0)).copied().unwrap_or(0);
        let gain = |k: &BTreeSet<String>| k.iter().filter(|k| often.contains(*k)).map(worth).sum::<usize>();
        let best = (0..pool.len()).max_by_key(|i| gain(&pool[*i].2) * 1000 / pool[*i].1).unwrap_or(0);
        let (seed, _, kinds) = pool.swap_remove(best);
        if check(&generate(seed), &options(seed)).is_ok() {
            kinds.into_iter().for_each(|k| *have.entry(k).or_default() += 1);
            picked.push(seed);
        }
    }
    picked.sort_unstable();
    let mut refused = BTreeMap::new();
    for seed in sample() {
        let pair = generate(seed);
        let could = |(kind, _, change): &(&'static str, _, &str)| {
            !refused.contains_key(kind) && kinds_of(seed).iter().any(|k| k.starts_with(change))
        };
        if LIMITS.iter().any(could)
            && let Err(f) = check(&pair, &options(seed))
        {
            for limit in refusal(&f, &pair).into_iter().flatten() {
                refused.entry(limit).or_insert(seed);
            }
        }
    }
    println!("CI_SEEDS: {picked:?}\nCI_REFUSED_SEEDS: {:?}", refused.values().collect::<BTreeSet<_>>());
    let missing: Vec<&String> = often.iter().filter(|k| !have.contains_key(*k)).collect();
    println!("in no pair that passes: {missing:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_is_one_pair() {
        assert_eq!(generate(7), generate(7));
        assert_ne!(generate(7), generate(8));
    }

    /// What the generator says it makes, it makes: without this, `from` once had no owned sequence.
    #[test]
    fn edits_reach_owned_sequences_and_identities() {
        let mut n = BTreeMap::<String, usize>::new();
        for k in (0..SAMPLE).flat_map(kinds_of) {
            *n.entry(k).or_default() += 1;
        }
        for kind in [
            "sequence owner added",
            "sequence owner changed",
            "sequence owner dropped",
            "column dropped, sequence it owns kept",
            "column dropped, sequence it owns too",
            "table dropped, sequence it owns kept",
            "table dropped, sequence it owns too",
            "identity added",
            "identity changed",
            "identity dropped",
        ] {
            assert!(n.get(kind).is_some_and(|n| *n >= 3), "{kind}: {:?} of {SAMPLE} pairs", n.get(kind));
        }
    }

    #[test]
    fn ci_pairs_have_every_kind_of_change_that_is_often_in_random_pairs() {
        let have: BTreeSet<String> = CI_SEEDS.iter().chain(CI_REFUSED_SEEDS).copied().flat_map(kinds_of).collect();
        let missing: Vec<String> = often().into_iter().filter(|k| !have.contains(k)).collect();
        assert!(missing.is_empty(), "no pair of CI_SEEDS has: {missing:?}; run pick_ci_pairs (docs/GENERATED_PAIRS.md)");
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
    fn fingerprint_failures_of_different_pairs_have_one_signature() {
        let model = |name: &str| {
            let schema = pgmig_model::Schema { name: name.into(), comment: None };
            Model { schemas: BTreeMap::from([(name.to_owned(), schema)]), ..Model::default() }
        };
        let signature =
            |a: &str, b: &str| fail("fingerprint", fingerprint_difference(&model(a), &model(b)).unwrap_or_default(), "").signature();
        assert_eq!(signature("s1", "s2"), "fingerprint: differs in: schema");
        assert_eq!(signature("s3", "s4"), signature("s1", "s2"));
        assert_eq!(fingerprint_difference(&model("s1"), &model("s1")), None);
    }

    #[test]
    fn only_documented_refusals_of_the_pairs_own_changes_are_accepted() {
        let refused = |reasons: &[&str]| Failure { refused: reasons.iter().map(|r| (*r).to_owned()).collect(), ..fail("plan", "", "") };
        let domain = |base| {
            let d = Domain { schema: "public", base, not_null: false, default: None, check: None };
            Schema { objs: BTreeMap::from([("d1".to_owned(), Obj::Domain(d))]) }
        };
        let pair = (domain(Ty::Int4), domain(Ty::Text));
        let base = "domain public.d1: the base type cannot change from integer to text; Postgres cannot change it in place";
        assert_eq!(refusal(&refused(&[base]), &pair), Some(BTreeSet::from(["domain"])));
        // Not when the pair changes no domain, nor next to a reason that is not documented.
        assert_eq!(refusal(&refused(&[base]), &(domain(Ty::Text), domain(Ty::Text))), None);
        assert_eq!(refusal(&refused(&[base, "table public.t1: column c1 cannot become NOT NULL"]), &pair), None);
        assert_eq!(refusal(&refused(&["domain public.d1: NOT NULL cannot be added"]), &pair), None);
        assert_eq!(refusal(&fail("plan", "another error", ""), &pair), None);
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
        let cycle = fail(
            "plan",
            "the changes depend on each other in a cycle: ALTER TABLE public.t1 ADD CONSTRAINT pk1 PRIMARY KEY (c); \
             ALTER TABLE public.t1 ADD CONSTRAINT fk1 FOREIGN KEY (c) REFERENCES public.t1(c)",
            "",
        );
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
        let pair = (s, Schema::default());
        assert_eq!(known_issue(&cycle, &pair), Some("tinkworks/pgmig#251"));
        // Nor is another cycle in a schema that has one, and a view in a cycle is not enough for #45.
        for other in [
            "ALTER TABLE public.t2 ADD CONSTRAINT x; ALTER TABLE public.t2 ADD CONSTRAINT y",
            "CREATE VIEW public.v1 AS SELECT c FROM public.t1",
        ] {
            assert_eq!(known_issue(&fail("plan", format!("the changes depend on each other in a cycle: {other}"), ""), &pair), None);
        }
    }

    /// A view the plan cannot drop is #45 only when a view that reads it is one the plan leaves.
    #[test]
    fn a_view_in_the_way_is_a_known_failure_only_when_the_plan_forgot_it() {
        let view = |from: &str| {
            Obj::View(View {
                schema: "public",
                materialized: false,
                barrier: false,
                from: from.into(),
                shape: Shape::Columns,
                cols: vec!["c1".into()],
                filter: false,
            })
        };
        let mut s = Schema::default();
        s.objs.insert("v1".into(), view("t1"));
        s.objs.insert("v2".into(), view("v1"));
        let pair = (s, Schema::default());
        let failure = |plan: &str| fail("apply", "cannot drop view v1 because other objects depend on it (SQLSTATE 2BP01)", plan);
        assert_eq!(known_issue(&failure("DROP VIEW public.v1;"), &pair), Some("tinkworks/pgmig#45"));
        assert_eq!(known_issue(&failure("DROP VIEW public.v1;\nDROP VIEW public.v2;"), &pair), None, "a wrong order");
        let left = |plan: &str| fail("left to change", "CreateView\nCREATE VIEW public.v2", plan);
        assert_eq!(known_issue(&left("DROP VIEW public.v1 CASCADE;"), &pair), Some("tinkworks/pgmig#45"));
        assert_eq!(known_issue(&left("DROP VIEW public.v1;"), &pair), None, "nothing took v2 along");
        let replaced = fail("left to change", "ReplaceView\n", "DROP VIEW public.v1 CASCADE;");
        assert_eq!(known_issue(&replaced, &pair), None, "a view that drifts");
        let cycle = |reader: &str| {
            let steps = format!("CREATE VIEW public.v1 AS SELECT 1; CREATE OR REPLACE VIEW {reader} AS SELECT 2; DROP VIEW public.v1");
            fail("plan", format!("the changes depend on each other in a cycle: {steps}"), "")
        };
        assert_eq!(known_issue(&cycle("public.v2"), &pair), Some("tinkworks/pgmig#45"));
        assert_eq!(known_issue(&cycle("public.v2"), &(Schema::default(), Schema::default())), None);
        let ty = |plan: &str| fail("apply", "cannot drop type e1 because other objects depend on it (SQLSTATE 2BP01)", plan);
        assert_eq!(known_issue(&ty("ALTER TYPE public.e1_pgmig_new RENAME TO e1;"), &pair), None, "no materialized view");
    }

    /// A key that cannot be dropped because its foreign key stayed on the partitions is pgmem's bug; one
    /// the plan drops before that foreign key is pgmig's.
    #[test]
    fn a_wrong_order_on_a_partitioned_table_is_not_a_constraint_that_stayed() {
        let id = Column { name: "c1".into(), ty: Ty::Int4, not_null: true, default: None, identity: None, comment: None };
        let table = Table {
            schema: "public",
            cols: vec![id],
            pk: Some(Key { id: "pk1".into(), named: true, cols: vec!["c1".into()] }),
            uniques: vec![],
            checks: vec![],
            fks: vec![Fk { id: "fk1".into(), named: true, col: "c1".into(), table: "t1".into(), on_delete: 0 }],
            partition: Some(PartitionBy {
                kind: PartKind::List,
                key: "c1".into(),
                parts: vec![Part { name: "p1".into(), bound: Some(1) }],
            }),
            comment: None,
        };
        let pair = (Schema { objs: BTreeMap::from([("t1".to_owned(), Obj::Table(table))]) }, Schema::default());
        let (fk, pk) = ("ALTER TABLE public.t1 DROP CONSTRAINT fk1;", "ALTER TABLE public.t1 DROP CONSTRAINT pk1;");
        let failure = |plan: String| {
            let error = "cannot drop constraint pk1 on table public.t1 because other objects depend on it (SQLSTATE 2BP01)";
            fail("apply", format!("{error}\n-- in the unit\n{plan}"), &plan)
        };
        assert!(stays_on_partitions(&failure(format!("{fk}\n{pk}\n")), &pair));
        assert!(!stays_on_partitions(&failure(format!("{pk}\n{fk}\n")), &pair));
    }

    #[test]
    fn shrinking_removes_what_does_not_matter() {
        let (from, to) = generate(3);
        let cands = candidates(&(from.clone(), to.clone()));
        assert!(!cands.is_empty());
        assert!(cands.iter().all(|c| c != &(from.clone(), to.clone())));
    }
}
