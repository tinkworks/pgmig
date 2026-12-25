//! The catalog identities behind a model's names.
//!
//! A [`pgmig_model::Model`] knows objects by name, so between two models a rename looks like a drop
//! and a create. The catalog tells them apart: a renamed object keeps its oid (a column its
//! `attnum`). Identities mean nothing outside the database, and the session's timeline, they were
//! read from, so they are kept beside the model rather than in it.

use std::collections::{BTreeMap, BTreeSet};

use pgmig_conn::Conn;
use pgmig_model::QualName;

use crate::{Result, USER_SCHEMA, run, text};

/// An object's oid, as the server prints it.
pub type Oid = String;

/// What identifies a column, and its type, in the catalog, and how its values are stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnIdentity {
    /// `attnum`: kept by a rename, never used again after a drop.
    pub number: String,
    /// `atttypid` and `atttypmod`: the same while the column's type is, whatever it is called.
    pub type_id: (Oid, String),
    pub layout: ColumnLayout,
}

/// How a column's values are laid out in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnLayout {
    /// `attlen`: the bytes every value takes, or `None` for a type of variable length.
    pub length: Option<u32>,
    /// `attalign`: a value starts at a multiple of this many bytes.
    pub align: u32,
}

impl ColumnLayout {
    fn read(attlen: &str, attalign: &str) -> ColumnLayout {
        let align = match attalign {
            "d" => 8,
            "i" => 4,
            "s" => 2,
            _ => 1,
        };
        // -1 and -2 mark a variable length.
        ColumnLayout { length: attlen.parse().ok(), align }
    }
}

/// The identities of a database's objects, by the names a model has them under. Objects an
/// extension owns are here too, although they are in no model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identities {
    schemas: BTreeMap<String, Oid>,
    schema_oids: BTreeSet<Oid>,
    relations: BTreeMap<QualName, Oid>,
    relation_names: BTreeMap<Oid, QualName>,
    domains: BTreeMap<QualName, Oid>,
    columns: BTreeMap<Oid, BTreeMap<String, ColumnIdentity>>,
    /// By the oid of the table or domain, then the name.
    constraints: BTreeMap<Oid, BTreeMap<String, Oid>>,
    constraint_oids: BTreeSet<Oid>,
}

impl Identities {
    pub fn schema(&self, name: &str) -> Option<&Oid> {
        self.schemas.get(name)
    }

    pub fn has_schema(&self, oid: &Oid) -> bool {
        self.schema_oids.contains(oid)
    }

    /// The oid of a table, materialized view or index.
    pub fn relation(&self, name: &QualName) -> Option<&Oid> {
        self.relations.get(name)
    }

    /// The name the table, materialized view or index `oid` has, or `None` when there is none.
    pub fn relation_name(&self, oid: &Oid) -> Option<&QualName> {
        self.relation_names.get(oid)
    }

    pub fn domain(&self, name: &QualName) -> Option<&Oid> {
        self.domains.get(name)
    }

    pub fn column(&self, table: &Oid, name: &str) -> Option<&ColumnIdentity> {
        self.columns.get(table)?.get(name)
    }

    /// The name the column numbered `number` of table `table` has, or `None` when there is none.
    pub fn column_name(&self, table: &Oid, number: &str) -> Option<&str> {
        self.columns.get(table)?.iter().find(|(_, c)| c.number == number).map(|(name, _)| name.as_str())
    }

    /// The oid of a constraint of the table or domain `owner`.
    pub fn constraint(&self, owner: &Oid, name: &str) -> Option<&Oid> {
        self.constraints.get(owner)?.get(name)
    }

    pub fn has_constraint(&self, oid: &Oid) -> bool {
        self.constraint_oids.contains(oid)
    }
}

/// The identities of the objects in the database `conn` is connected to.
pub fn identities(conn: &mut Conn) -> Result<Identities> {
    let mut ids = Identities::default();

    let what = "schema identities";
    for row in run(conn, what, &format!("SELECT n.nspname, n.oid FROM pg_namespace n WHERE {USER_SCHEMA}"))? {
        let oid = text(&row, 1, what)?;
        ids.schema_oids.insert(oid.clone());
        ids.schemas.insert(text(&row, 0, what)?, oid);
    }

    let what = "relation identities";
    let relations = format!(
        "SELECT n.nspname, c.relname, c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'm', 'i', 'I') AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &relations)? {
        let name = QualName::new(text(&row, 0, what)?, text(&row, 1, what)?);
        let oid = text(&row, 2, what)?;
        ids.relation_names.insert(oid.clone(), name.clone());
        ids.relations.insert(name, oid);
    }

    let what = "domain identities";
    let domains = format!(
        "SELECT n.nspname, t.typname, t.oid FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
         WHERE t.typtype = 'd' AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &domains)? {
        ids.domains.insert(QualName::new(text(&row, 0, what)?, text(&row, 1, what)?), text(&row, 2, what)?);
    }

    let what = "column identities";
    let columns = format!(
        "SELECT a.attrelid, a.attname, a.attnum, a.atttypid, a.atttypmod, a.attlen, a.attalign \
         FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p', 'm') AND a.attnum > 0 AND NOT a.attisdropped AND {USER_SCHEMA}"
    );
    for row in run(conn, what, &columns)? {
        let column = ColumnIdentity {
            number: text(&row, 2, what)?,
            type_id: (text(&row, 3, what)?, text(&row, 4, what)?),
            layout: ColumnLayout::read(&text(&row, 5, what)?, &text(&row, 6, what)?),
        };
        ids.columns.entry(text(&row, 0, what)?).or_default().insert(text(&row, 1, what)?, column);
    }

    // A constraint belongs to a table (`conrelid`) or to a domain (`contypid`); the other is 0.
    let what = "constraint identities";
    let constraints = format!(
        "SELECT CASE WHEN co.conrelid <> 0 THEN co.conrelid ELSE co.contypid END, co.conname, co.oid \
         FROM pg_constraint co JOIN pg_namespace n ON n.oid = co.connamespace WHERE {USER_SCHEMA}"
    );
    for row in run(conn, what, &constraints)? {
        let oid = text(&row, 2, what)?;
        ids.constraint_oids.insert(oid.clone());
        ids.constraints.entry(text(&row, 0, what)?).or_default().insert(text(&row, 1, what)?, oid);
    }
    Ok(ids)
}
