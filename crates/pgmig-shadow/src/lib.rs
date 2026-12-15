//! The shadow database: where pgmig executes SQL to learn what it means.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pgmig_conn::Conn;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(feature = "pgmem")]
    #[error("starting pgmem: {0}")]
    Pgmem(String),
    #[error(
        "the embedded pgmem shadow is not included in this build: rebuild with the pgmem feature of pgmig-shadow \
         (the shadow feature of pgmig), or use an empty real Postgres database as the shadow instead"
    )]
    PgmemDisabled,
    #[error("shadow database: {0}")]
    Conn(#[from] pgmig_conn::Error),
    #[error("the shadow database must be empty, but it contains {0} user objects; pgmig wipes it after each use")]
    NotEmpty(i64),
    #[error("forking the shadow database: {0}")]
    Fork(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Shadow {
    /// `None` only after a failed Postgres fork lost its source connection; Drop then wipes
    /// nothing.
    conn: Option<Conn>,
    backend: Backend,
}

enum Backend {
    // Held so the server outlives the connection; it stops on drop.
    #[cfg(feature = "pgmem")]
    Pgmem {
        server: pgmem::Server,
    },
    Postgres {
        conninfo: String,
        database: PostgresDatabase,
    },
}

/// What a real Postgres shadow does with its database when it is dropped, and how it was made.
enum PostgresDatabase {
    /// The database given to [`Shadow::postgres`]: its objects are wiped.
    Wipe,
    /// A database created by [`Shadow::fork`]: it is dropped, not wiped.
    Fork { name: String, admin_conninfo: String },
}

impl Shadow {
    /// A fresh embedded pgmem instance. Without the `pgmem` feature this is
    /// [`Error::PgmemDisabled`], so the API stays the same in both builds.
    #[cfg(feature = "pgmem")]
    pub fn pgmem() -> Result<Shadow> {
        let server = pgmem::Server::start().map_err(|e| Error::Pgmem(e.to_string()))?;
        let conn = Conn::connect(&server.conninfo())?;
        Ok(Shadow { conn: Some(conn), backend: Backend::Pgmem { server } })
    }

    /// Without the `pgmem` feature there is no embedded instance to start.
    #[cfg(not(feature = "pgmem"))]
    pub fn pgmem() -> Result<Shadow> {
        Err(Error::PgmemDisabled)
    }

    /// A real Postgres database. It must be empty; it is wiped when the shadow is dropped.
    pub fn postgres(conninfo: &str) -> Result<Shadow> {
        let mut conn = Conn::connect(conninfo)?;
        let rows = conn.query(USER_OBJECTS)?;
        let count = rows.first().and_then(|r| r.first().cloned().flatten()).and_then(|v| v.parse().ok()).unwrap_or(0);
        if count > 0 {
            return Err(Error::NotEmpty(count));
        }
        Ok(Shadow { conn: Some(conn), backend: Backend::Postgres { conninfo: conninfo.to_owned(), database: PostgresDatabase::Wipe } })
    }

    /// A new, independent shadow holding the same committed state as this one, without replaying
    /// its DDL: pgmem shares its state copy-on-write (`Server::fork`); a real Postgres database is
    /// copied with `CREATE DATABASE ... TEMPLATE` on the same server and the copy is dropped when
    /// it is dropped. The original stays usable, and dropping either leaves the other intact.
    ///
    /// On Postgres the copy is made through another database on the server, and the template must
    /// have no other sessions, so the shadow's own connection is closed and reopened while the copy
    /// is made.
    pub fn fork(&mut self) -> Result<Shadow> {
        #[cfg(feature = "pgmem")]
        if let Backend::Pgmem { server } = &mut self.backend {
            let forked = server.fork().map_err(|e| Error::Fork(e.to_string()))?;
            let conn = Conn::connect(&forked.conninfo())?;
            return Ok(Shadow { conn: Some(conn), backend: Backend::Pgmem { server: forked } });
        }
        let conninfo = match &self.backend {
            Backend::Postgres { conninfo, .. } => conninfo.clone(),
            #[cfg(feature = "pgmem")]
            Backend::Pgmem { .. } => return Err(Error::Fork("pgmem fork failed to return".into())),
        };
        self.fork_postgres(&conninfo)
    }

    fn fork_postgres(&mut self, conninfo: &str) -> Result<Shadow> {
        let Some(mut old) = self.conn.take() else {
            return Err(Error::Fork("this shadow has no connection to fork".into()));
        };
        let source_db = match current_database(&mut old) {
            Ok(name) => name,
            Err(e) => {
                self.conn = Some(old);
                return Err(e);
            }
        };
        let candidates = match admin_databases(&mut old, &source_db) {
            Ok(names) => names,
            Err(e) => {
                self.conn = Some(old);
                return Err(e);
            }
        };
        let (mut admin, admin_conninfo) = match connect_admin(conninfo, &candidates) {
            Ok(found) => found,
            Err(e) => {
                self.conn = Some(old);
                return Err(e);
            }
        };
        let source_conninfo = with_dbname(conninfo, &source_db);
        let name = next_fork_name();
        // The template database cannot have another session while it is copied: close the source
        // session, copy through the admin connection, then reopen the source connection. The
        // admin connection stays local, so a failure never leaves this shadow wiping an admin
        // database on drop.
        drop(old);
        if let Err(e) = create_database(&mut admin, &name, &source_db) {
            self.conn = Conn::connect(&source_conninfo).ok();
            return Err(Error::Conn(e));
        }
        let fork_conninfo = with_dbname(conninfo, &name);
        let fork_conn = match Conn::connect(&fork_conninfo) {
            Ok(c) => c,
            Err(e) => {
                let _ = drop_database(&mut admin, &name);
                self.conn = Conn::connect(&source_conninfo).ok();
                return Err(Error::Conn(e));
            }
        };
        match Conn::connect(&source_conninfo) {
            Ok(c) => self.conn = Some(c),
            Err(e) => {
                let _ = drop_database(&mut admin, &name);
                return Err(Error::Conn(e));
            }
        }
        Ok(Shadow {
            conn: Some(fork_conn),
            backend: Backend::Postgres { conninfo: fork_conninfo, database: PostgresDatabase::Fork { name, admin_conninfo } },
        })
    }

    /// Execute SQL in the shadow database.
    pub fn load(&mut self, sql: &str) -> Result<()> {
        self.conn().batch(sql)?;
        Ok(())
    }

    pub fn conn(&mut self) -> &mut Conn {
        self.conn.as_mut().expect("shadow has no connection after a failed fork")
    }
}

impl Drop for Shadow {
    fn drop(&mut self) {
        match &self.backend {
            Backend::Postgres { database: PostgresDatabase::Wipe, .. } => {
                // Best effort: a failure leaves objects behind, which the next `postgres()` reports.
                if let Some(conn) = self.conn.as_mut() {
                    let _ = wipe(conn);
                }
            }
            Backend::Postgres { conninfo, database: PostgresDatabase::Fork { name, admin_conninfo } } => {
                drop_fork_db(admin_conninfo, conninfo, name);
            }
            #[cfg(feature = "pgmem")]
            Backend::Pgmem { .. } => {}
        }
    }
}

fn drop_fork_db(admin_conninfo: &str, conninfo: &str, name: &str) {
    if let Ok(mut c) = Conn::connect(admin_conninfo)
        && c.batch(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", quote_ident(name))).is_ok()
    {
        return;
    }
    for admin in ["postgres", "template1"] {
        let ci = with_dbname(conninfo, admin);
        if let Ok(mut c) = Conn::connect(&ci)
            && c.batch(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", quote_ident(name))).is_ok()
        {
            return;
        }
    }
}

fn current_database(conn: &mut Conn) -> Result<String> {
    let rows = conn.query("SELECT current_database()")?;
    match rows.first().and_then(|r| r.first().cloned().flatten()) {
        Some(name) => Ok(name),
        None => Err(Error::Fork("the server did not say which database is connected".into())),
    }
}

fn admin_databases(conn: &mut Conn, source_db: &str) -> Result<Vec<String>> {
    let rows = conn.query("SELECT datname FROM pg_database WHERE datallowconn")?;
    let mut names: Vec<String> = rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).filter(|n| n != source_db).collect();
    names.sort_by_key(|n| match n.as_str() {
        "postgres" => 0,
        "template1" => 1,
        _ => 2,
    });
    Ok(names)
}

fn connect_admin(conninfo: &str, candidates: &[String]) -> Result<(Conn, String)> {
    let mut last = None;
    for db in candidates {
        let ci = with_dbname(conninfo, db);
        match Conn::connect(&ci) {
            Ok(c) => return Ok((c, ci)),
            Err(e) => last = Some(e),
        }
    }
    match last {
        Some(e) => Err(Error::Conn(e)),
        None => Err(Error::Fork("no other database on the server to connect to".into())),
    }
}

fn next_fork_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("pgmig_shadow_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn create_database(conn: &mut Conn, name: &str, template: &str) -> pgmig_conn::Result<()> {
    let sql = format!("CREATE DATABASE {} TEMPLATE {}", quote_ident(name), quote_ident(template));
    for attempt in 0..200 {
        match conn.batch(&sql) {
            Ok(()) => return Ok(()),
            // 55006: the template is being accessed by other users; our own closed session may
            // take a moment to go away.
            Err(e) if e.code.as_deref() == Some("55006") && attempt < 199 => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns on its last attempt")
}

fn drop_database(conn: &mut Conn, name: &str) -> pgmig_conn::Result<()> {
    conn.batch(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", quote_ident(name)))
}

/// `conninfo` (URL or key/value) with its database name replaced by `dbname`. Other settings,
/// including TLS, are kept as written.
fn with_dbname(conninfo: &str, dbname: &str) -> String {
    if conninfo.starts_with("postgres://") || conninfo.starts_with("postgresql://") {
        url_with_dbname(conninfo, dbname)
    } else {
        key_value_with_dbname(conninfo, dbname)
    }
}

fn url_with_dbname(url: &str, dbname: &str) -> String {
    let Some(scheme_end) = url.find("://").map(|i| i + 3) else { return url.to_owned() };
    let after_userinfo = url[scheme_end..].find('@').map_or(scheme_end, |at| scheme_end + at + 1);
    let authority_end = url[after_userinfo..].find(['/', '?']).map_or(url.len(), |i| after_userinfo + i);
    let authority = &url[..authority_end];
    let rest = &url[authority_end..];
    let query = match rest.find('?') {
        Some(i) => &rest[i + 1..],
        None => "",
    };
    let query = query_without_dbname(query);
    let mut out = format!("{authority}/{}", percent_encode(dbname));
    if !query.is_empty() {
        out.push('?');
        out.push_str(&query);
    }
    out
}

fn query_without_dbname(query: &str) -> String {
    query
        .split('&')
        .filter(|param| {
            let key = param.split('=').next().unwrap_or("");
            percent_decode(key) != "dbname"
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let hex = |b: u8| (b as char).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(h), Some(l)) = (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn skip_ws(it: &mut std::iter::Peekable<std::str::CharIndices<'_>>) {
    while it.next_if(|&(_, c)| c.is_whitespace()).is_some() {}
}

fn key_value_with_dbname(s: &str, dbname: &str) -> String {
    let mut out = String::with_capacity(s.len() + dbname.len() + 16);
    let mut copied_to = 0;
    let mut it = s.char_indices().peekable();
    loop {
        skip_ws(&mut it);
        let Some(&(start, _)) = it.peek() else { break };
        while it.next_if(|&(_, c)| !c.is_whitespace() && c != '=').is_some() {}
        let key_end = it.peek().map_or(s.len(), |&(i, _)| i);
        let key = &s[start..key_end];
        skip_ws(&mut it);
        if it.next_if(|&(_, c)| c == '=').is_none() {
            break;
        }
        skip_ws(&mut it);
        if !skip_value(&mut it) {
            break;
        }
        let end = it.peek().map_or(s.len(), |&(i, _)| i);
        if key == "dbname" {
            out.push_str(&s[copied_to..start]);
            copied_to = end;
        }
    }
    out.push_str(&s[copied_to..]);
    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str("dbname='");
    for ch in dbname.chars() {
        if matches!(ch, '\\' | '\'') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

/// Advance past one key/value token's value; false when it is unterminated.
fn skip_value(it: &mut std::iter::Peekable<std::str::CharIndices<'_>>) -> bool {
    if it.next_if(|&(_, c)| c == '\'').is_some() {
        let mut closed = false;
        while let Some((_, c)) = it.next() {
            if c == '\\' {
                let _ = it.next();
            } else if c == '\'' {
                closed = true;
                break;
            }
        }
        return closed;
    }
    loop {
        match it.next() {
            None => return true,
            Some((_, '\\')) => {
                let _ = it.next();
            }
            Some((_, c)) if c.is_whitespace() => return true,
            Some(_) => {}
        }
    }
}

fn wipe(conn: &mut Conn) -> pgmig_conn::Result<()> {
    let schemas = conn.query(&format!("SELECT n.nspname FROM pg_namespace n WHERE {USER_SCHEMA}"))?;
    let mut sql = String::new();
    for name in schemas.into_iter().filter_map(|r| r.into_iter().next().flatten()) {
        sql.push_str(&format!("DROP SCHEMA \"{}\" CASCADE;\n", name.replace('"', "\"\"")));
    }
    // Recreate `public` as a new database has it (PostgreSQL 15+).
    sql.push_str("CREATE SCHEMA IF NOT EXISTS public AUTHORIZATION pg_database_owner;\nGRANT USAGE ON SCHEMA public TO PUBLIC;\n");
    sql.push_str(PUBLIC_COMMENT);
    conn.batch(&sql)
}

/// The comment a new database's `public` schema has (`pgmig_model::PUBLIC_SCHEMA_COMMENT`).
pub const PUBLIC_COMMENT: &str = "COMMENT ON SCHEMA public IS 'standard public schema';\n";

const USER_SCHEMA: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_'";

const USER_OBJECTS: &str = "\
SELECT (SELECT count(*) FROM pg_namespace n WHERE n.nspname <> 'public' AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_')
     + (SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_')
     + (SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
        WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND left(n.nspname, 3) <> 'pg_')";

#[cfg(test)]
mod tests {
    use super::with_dbname;

    fn config(s: &str) -> pgmig_conn::postgres::Config {
        s.parse().expect("valid conninfo")
    }

    #[test]
    fn replaces_the_database_in_key_value_conninfo() {
        let base = "host=127.0.0.1 port=5432 user=postgres sslmode=disable";
        let out = with_dbname(base, "shadow_1");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("shadow_1"));
        assert_eq!(c.get_ports(), [5432]);
        assert_eq!(c.get_user(), Some("postgres"));
        assert_eq!(out.matches("dbname").count(), 1, "{out}");

        let with_existing = "host=db dbname=old user=u";
        let out = with_dbname(with_existing, "new");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("new"));
        assert_eq!(c.get_hosts().len(), 1);
        assert_eq!(c.get_user(), Some("u"));
        assert!(!out.contains("old"), "{out}");

        let quoted = "host=db dbname='a b' user=u";
        let out = with_dbname(quoted, "x'y\\z");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("x'y\\z"));
    }

    #[test]
    fn replaces_the_database_in_url_conninfo() {
        let out = with_dbname("postgres://user@localhost:5433/old?sslmode=require", "new");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("new"));
        assert_eq!(c.get_ports(), [5433]);
        assert_eq!(out, "postgres://user@localhost:5433/new?sslmode=require");

        let out = with_dbname("postgresql://host?sslmode=disable&dbname=old", "new");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("new"));
        assert_eq!(out, "postgresql://host/new?sslmode=disable");

        let out = with_dbname("postgres://u@[::1]:5432/old", "new");
        let c = config(&out);
        assert_eq!(c.get_dbname(), Some("new"));
        assert_eq!(out, "postgres://u@[::1]:5432/new");
    }
}
