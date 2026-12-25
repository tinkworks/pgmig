//! Naming the objects of a model one by one: what lint findings are about.

use std::fmt;

use crate::{ConstraintKind, Model, QualName};

/// An object of a [`Model`], by name. It prints as lint messages name it: `app`, `public.t`,
/// `public.t.c`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Object {
    Schema(String),
    Table(QualName),
    Column(QualName, String),
    /// An index no constraint owns.
    Index(QualName, String),
    ForeignKey(QualName, String),
    /// A check constraint of a table or a domain (the two cannot share a name: a table's row type
    /// has the table's).
    Check(QualName, String),
    /// A primary key, unique or exclusion constraint.
    Key(QualName, String),
}

impl Object {
    /// What messages call this kind of object.
    pub fn kind(&self) -> &'static str {
        match self {
            Object::Schema(_) => "schema",
            Object::Table(_) => "table",
            Object::Column(..) => "column",
            Object::Index(..) => "index",
            Object::ForeignKey(..) => "foreign key",
            Object::Check(..) => "check",
            Object::Key(..) => "constraint",
        }
    }

    /// The object's own name, without its schema and table.
    pub fn name(&self) -> &str {
        match self {
            Object::Schema(name) => name,
            Object::Table(table) => &table.name,
            Object::Column(_, name)
            | Object::Index(_, name)
            | Object::ForeignKey(_, name)
            | Object::Check(_, name)
            | Object::Key(_, name) => name,
        }
    }
}

impl fmt::Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Object::Schema(name) => f.write_str(name),
            Object::Table(table) => write!(f, "{table}"),
            Object::Column(of, name)
            | Object::Index(of, name)
            | Object::ForeignKey(of, name)
            | Object::Check(of, name)
            | Object::Key(of, name) => write!(f, "{of}.{name}"),
        }
    }
}

impl Model {
    /// The model's schemas, tables, columns, indexes and constraints, in its order. A partition's
    /// are its own only: what it has from its parent is the parent's.
    pub fn objects(&self) -> Vec<Object> {
        let mut out: Vec<Object> = self.schemas.keys().cloned().map(Object::Schema).collect();
        for (table, t) in &self.tables {
            out.push(Object::Table(table.clone()));
            out.extend(t.columns.iter().map(|c| Object::Column(table.clone(), c.name.clone())));
            out.extend(t.indexes.iter().map(|i| Object::Index(table.clone(), i.name.clone())));
            out.extend(t.constraints.iter().map(|c| match c.kind {
                ConstraintKind::ForeignKey => Object::ForeignKey(table.clone(), c.name.clone()),
                ConstraintKind::Check => Object::Check(table.clone(), c.name.clone()),
                ConstraintKind::PrimaryKey | ConstraintKind::Unique | ConstraintKind::Exclusion => {
                    Object::Key(table.clone(), c.name.clone())
                }
            }));
        }
        for (domain, d) in &self.domains {
            out.extend(d.constraints.iter().map(|c| Object::Check(domain.clone(), c.name.clone())));
        }
        out
    }
}
