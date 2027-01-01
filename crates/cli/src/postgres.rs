//! Connects to PostgreSQL with the `psql` command, which handles the connection and the password

use crate::session::{Database, Existing, Row, Session, text};
use sqpt_core::emit::Emitter;
use sqpt_core::ir::RelId;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::process::Command;

pub struct Postgres {
    session: Session,
    readonly: bool,
}

impl Postgres {
    pub fn open(database: &OsStr, readonly: bool) -> Result<Postgres, String> {
        let mut command = Command::new("psql");
        // If psql asked for a password, it could read the SQL that follows as the password. So never let it ask (-w)
        command
            .env("PGCLIENTENCODING", "UTF8")
            .args(["-X", "-q", "-A", "-t", "-w", "-v", "ON_ERROR_STOP=1", "-d"])
            .arg(database);
        let session = Session::start("psql", "\\echo", "https://www.postgresql.org/download/", &mut command)?;
        let mut db = Postgres { session, readonly };
        // Use the default for settings that could change the meaning of the generated SQL
        db.execute("set client_min_messages = warning")?;
        db.execute("set standard_conforming_strings = on")?;
        db.execute("set transform_null_equals = off")?;
        Ok(db)
    }

    fn lines(&mut self, command: &str) -> Result<Vec<String>, String> {
        let text = String::from_utf8(self.session.send(command)?).map_err(|e| self.session.unreadable(e))?;
        Ok(text.lines().map(Into::into).collect())
    }

    /// Receives one JSON object per line. Values are strings, so that numbers keep all their digits.
    /// `t.*` is always the row, while `t` would be a column with that name if there is one
    fn rows(&mut self, sql: &str, limit: &str) -> Result<Vec<Row>, String> {
        let lines = self.lines(&format!(
            "select (select json_object_agg(key, value order by n) from json_each_text(row_to_json(t.*)) with ordinality as e(key, value, n))\n\
             from (\n{sql}\n) as t{limit};"
        ))?;
        lines
            .iter()
            .map(|l| serde_json::from_str(l).map_err(|e| self.session.unreadable(e)))
            .collect()
    }

    /// Whether `create or replace view` can replace it. That keeps the names and types of the old columns and can only add columns at the end
    fn replaceable(&mut self, sql: &Emitter, old: &Existing) -> Result<bool, String> {
        if old.kind != "view" || sql.p.rels[old.model].is_created_as_table() {
            return Ok(false);
        }
        let before = self.lines(&format!(
            "select attname || '|' || format_type(atttypid, atttypmod) from pg_attribute where attrelid = {} and attnum > 0 order by attnum;",
            old.id
        ))?;
        // Get only the names and types of the result columns, without running the query
        let after = self.lines(&format!("{}\n\\gdesc", sql.calculation_sql(old.model)))?;
        Ok(after.starts_with(&before))
    }
}

impl Database for Postgres {
    /// With the default, read committed, changes by other connections could appear after the assumptions were checked
    fn begin(&mut self) -> Result<(), String> {
        let mode = if self.readonly { "read only" } else { "read write" };
        self.execute(&format!("begin isolation level repeatable read {mode}"))
    }
    fn execute(&mut self, sql: &str) -> Result<(), String> {
        self.session.query(sql).map(|_| ())
    }
    fn select(&mut self, sql: &str, limit: usize) -> Result<Vec<Row>, String> {
        self.rows(sql, &format!(" limit {limit}"))
    }
    fn default_schema(&mut self) -> Result<String, String> {
        Ok(self.lines("select current_schema();")?.concat())
    }
    fn existing(&mut self, sql: &Emitter, model: RelId) -> Result<Vec<Existing>, String> {
        // Unquoted names become lower case, and long names are cut
        let name = |s: &str| format!("{}::name", text(&s.to_ascii_lowercase()));
        let schema = match sql.schema {
            Some(s) => name(s.rsplit('.').next().unwrap_or(s)),
            // A name without a schema is looked up in the system catalog first
            None => "current_schema(), 'pg_catalog'".into(),
        };
        let found = self.rows(
            &format!(
                "select c.oid::text as id, case c.relkind when 'v' then 'view' when 'r' then 'table' else 'other' end as kind, \
                 obj_description(c.oid, 'pg_class') as comment \
                 from pg_class as c join pg_namespace as n on n.oid = c.relnamespace \
                 where c.relname = {} and n.nspname in ({schema})",
                name(&sql.p.rels[model].sql_name())
            ),
            "",
        )?;
        let get = |row: &Row, key: &str| row[key].as_str().map(String::from);
        Ok(found
            .iter()
            .map(|row| Existing {
                model,
                id: get(row, "id").unwrap_or_default(),
                kind: get(row, "kind").unwrap_or_default(),
                comment: get(row, "comment"),
            })
            .collect())
    }
    /// Also drops the views that read something to be dropped. If sqpt did not create such a view, this fails, because it does not use `cascade`
    fn drop_outdated(&mut self, sql: &Emitter, old: &[Existing]) -> Result<(), String> {
        let mut outdated = BTreeSet::new();
        for e in old {
            if !self.replaceable(sql, e)? {
                outdated.insert(e.id.as_str());
            }
        }
        if outdated.is_empty() {
            return Ok(());
        }
        let ids: Vec<_> = outdated.iter().map(|id| format!("({id}::oid)")).collect();
        let order = self.lines(&format!(
            "with recursive used(id, depth) as (\n  select id, 0 from (values {}) as v(id)\n  union\n  \
             select r.ev_class, used.depth + 1 from used\n  \
             join pg_depend as d on d.refclassid = 'pg_class'::regclass and d.refobjid = used.id and d.classid = 'pg_rewrite'::regclass\n  \
             join pg_rewrite as r on r.oid = d.objid and r.ev_class <> used.id\n)\n\
             select id from used group by id order by max(depth) desc;",
            ids.join(", ")
        ))?;
        for id in order {
            if let Some(e) = old.iter().find(|e| e.id == id) {
                let name = sql.physical(e.model);
                self.execute(&format!("drop {} {name}", e.kind))
                    .map_err(|m| format!("cannot replace {} {name}\n{m}", e.kind))?;
            }
        }
        Ok(())
    }
    fn create_sql(&self, sql: &Emitter, model: RelId) -> String {
        if sql.p.rels[model].is_created_as_table() {
            // The statement written by `build` cannot be used, because it begins and commits its own transaction
            return format!("create table {} as\n{}", sql.physical(model), sql.model_sql(model));
        }
        sql.create_sql(model)
    }
    fn place(&mut self) -> Result<String, String> {
        Ok(format!("database {}", self.lines("select current_database();")?.concat()))
    }
}
