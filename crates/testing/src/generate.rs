//! Creates random sources, CTEs, models and contracts as text in the language,
//! so that they take the same path as user input, from parsing to the proof.

use sqpt_core::ir::*;
use sqpt_core::search::Rng;
use sqpt_syntax::ast::Type;

#[derive(Clone)]
struct Table {
    name: String,
    cols: Vec<(String, Type)>,
    /// An upstream table that a contract on totals can refer to
    bases: Vec<(String, String)>,
    /// A `row_number()` column
    ranks: Vec<String>,
}

type Column = (String, Type);

/// A function. `{0}` and `{1}` in the calculation are the arguments
struct Function {
    name: String,
    params: Vec<Type>,
    returns: Type,
    body: String,
}

struct Gen<'a> {
    rng: &'a mut Rng,
    functions: Vec<Function>,
}

/// Marks that put a function call and its written-out calculation side by side. They are not nested
const CALL: [char; 3] = ['\u{1}', '\u{2}', '\u{3}'];

/// Marks a calculation that starts with a `case` without else
const CASE: &str = "\u{5}";

/// Keeps only the calls in marked text, or only the written-out calculations if `expand` is true
fn choose(text: &str, expand: bool) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(CALL[0]) {
        let (call, after) = after.split_once(CALL[1]).unwrap();
        let (body, after) = after.split_once(CALL[2]).unwrap();
        out += before;
        out += if expand { body } else { call };
        rest = after;
    }
    out + rest
}

/// Whether it divides by something else than 2. The sum of such values depends on the order of the rows,
/// so later queries do not use them
fn is_inexact(sql: &str) -> bool {
    sql.replace(" / 2", "").contains(" / ")
}

/// Whether it is only a `row_number()` or a rank
fn is_number(sql: &str) -> bool {
    ["row_number()", "rank()", "dense_rank()"].iter().any(|f| sql.starts_with(f))
}

/// Text to compare, without positions
fn shape(p: &Program) -> String {
    let mut p = p.clone();
    (p.functions, p.calls) = (vec![], vec![]);
    for r in &mut p.rels {
        r.span = Default::default();
        r.claims.iter_mut().for_each(|c| c.span = Default::default());
        if let Some(query) = r.written_mut() {
            for t in &mut query.tables {
                t.span = Default::default();
                t.not_in.iter_mut().for_each(|n| n.span = Default::default());
            }
        }
    }
    format!("{p:?}")
}

pub fn program(rng: &mut Rng) -> (String, Program) {
    let mut g = Gen { rng, functions: vec![] };
    let mut text = String::new();
    for i in 0..g.rng.below(3) {
        text += &g.function(i);
    }
    let mut tables = vec![];
    for i in 0..2 + g.rng.below(2) {
        let (t, s) = g.source(i);
        tables.push(t);
        text += &s;
    }
    for i in 0..1 + g.rng.below(2) {
        let (t, s) = g.model(i, &tables);
        // Make the second level likely to use the models of the first
        tables.insert(0, t);
        text += &s;
    }
    let resolve = |text: &str| {
        let items = sqpt_syntax::parse(0, text).unwrap_or_else(|e| panic!("{text}\n{e:?}"));
        sqpt_core::resolve(items).unwrap_or_else(|e| panic!("{text}\n{e:?}"))
    };
    let expanded = choose(&text, true);
    let text = choose(&text, false);
    let mut p = resolve(&text);
    if !p.functions.is_empty() {
        // Using a function gives the same result as writing out the calculation
        assert_eq!(shape(&p), shape(&resolve(&expanded)), "{text}\n{expanded}");
    }
    // Only one grain can be written, so add all sets of 1 or 2 columns and check them at once
    for rel in p.rels.iter_mut().filter(|r| !r.is_source() && !r.is_part()) {
        let n = rel.cols.len();
        for i in 0..n {
            for j in i..n {
                let g = if i == j { vec![i] } else { vec![i, j] };
                rel.claims.push(Claim {
                    kind: ClaimKind::Grain(g),
                    tested: None,
                    span: rel.span,
                });
            }
        }
    }
    (text, p)
}

/// How often to convert a value of this type
fn cast_chance(t: Type, often: usize, rarely: usize) -> usize {
    if matches!(t, Type::Text | Type::Date | Type::Timestamp | Type::TimestampTz) {
        often
    } else {
        rarely
    }
}

impl Gen<'_> {
    fn ty(&mut self) -> Type {
        match self.rng.below(25) {
            0..12 => Type::Int,
            12..15 => Type::Decimal,
            15..18 => Type::Text,
            18 | 19 => Type::Date,
            20 => Type::Timestamp,
            21..24 => Type::TimestampTz,
            _ => Type::Bool,
        }
    }

    fn num(&mut self) -> String {
        self.rng.pick(&["-2", "-1", "0", "0", "1", "1", "2", "3"]).to_string()
    }

    fn constant(&mut self, ty: Type) -> String {
        match ty {
            Type::Int => self.num(),
            Type::Decimal | Type::Float => self.rng.pick(&["-1.5", "-1", "0", "0.5", "1.0", "2", "0.125"]).to_string(),
            Type::Text => self.rng.pick(&["'a'", "'a'", "'b'", "'b'", "''", "'1'", "'A'"]).to_string(),
            Type::Date => self
                .rng
                .pick(&["date '2024-01-01'", "date '2024-01-02'", "date '2024-02-01'"])
                .to_string(),
            Type::Timestamp => self
                .rng
                .pick(&["timestamp '2024-01-01 00:00:00'", "timestamp '2024-01-01 15:00:00'"])
                .to_string(),
            Type::TimestampTz => self
                .rng
                .pick(&["timestamptz '2024-01-01 09:00:00+09:00'", "timestamptz '2024-01-01 10:00:00-05:00'"])
                .to_string(),
            Type::Bool => self.rng.pick(&["true", "false"]).to_string(),
        }
    }

    /// Like `constant`, but also values that depend on today
    fn fixed(&mut self, ty: Type) -> String {
        match ty {
            Type::Date if self.rng.chance(40) => self.day(),
            Type::TimestampTz if self.rng.chance(40) => format!("start_of_day({}, '{}')", self.day(), self.zone()),
            _ => self.constant(ty),
        }
    }

    fn zone(&mut self) -> &'static str {
        self.rng.pick(&["UTC", "Asia/Tokyo", "Asia/Tokyo"])
    }

    /// It is February 29 in UTC and March 1 in Tokyo
    fn day(&mut self) -> String {
        if self.rng.chance(25) {
            return self.start().0;
        }
        match self.rng.below(5) {
            0 => "date '2024-02-29'".into(),
            1 => "date '2024-03-01'".into(),
            2 => format!("today('{}')", self.zone()),
            _ => format!("today('{}') - 1", self.zone()),
        }
    }

    /// One of many ways to say that a column is on a day. Some of them are slightly wrong
    fn on_day(&mut self, c: &str, t: Type, zone: &str, day: &str) -> String {
        let local = format!("{c} at time zone '{zone}'");
        let (date, start, end) = match t {
            Type::Date => (c.to_string(), day.to_string(), format!("{day} + 1")),
            Type::Timestamp => {
                return self
                    .rng
                    .pick(&[
                        "cast(C as date) = date '2024-02-29'",
                        "cast(C as date) < date '2024-03-01' and cast(C as date) >= date '2024-02-29'",
                        "date_trunc('day', C) = timestamp '2024-02-29 00:00:00'",
                        "C >= timestamp '2024-02-29 00:00:00' and C < timestamp '2024-03-01 00:00:00'",
                        "C between timestamp '2024-02-29 00:00:00' and timestamp '2024-02-29 23:59:59'",
                        "date_trunc('month', cast(C as date)) = date '2024-02-01'",
                    ])
                    .replace('C', c);
            }
            _ => (
                format!("cast({local} as date)"),
                format!("start_of_day({day}, '{zone}')"),
                format!("start_of_day({day} + 1, '{zone}')"),
            ),
        };
        match self.rng.below(8) {
            0 | 1 => format!("{date} = {day}"),
            2 => format!("{date} >= {day} and {date} < {day} + 1"),
            3 => format!("{date} > {day} - 1 and {date} <= {day}"),
            4 if t != Type::Date => format!("{local} between timestamp '2024-02-29 00:00:00' and timestamp '2024-02-29 23:59:59'"),
            5 => format!("{c} >= {start} and {c} <= {end}"),
            _ => format!("{c} >= {start} and {c} < {end}"),
        }
    }

    /// The start of a longer period, its unit, and what to add for the end
    fn start(&mut self) -> (String, &'static str, &'static str) {
        let (unit, length) = *self.rng.pick(&[
            ("month", "interval '1 month'"),
            ("month", "interval '1 month'"),
            ("month", "interval '1 month'"),
            ("quarter", "interval '3 months'"),
            ("year", "interval '1 year'"),
            ("week", "7"),
        ]);
        let start = match self.rng.below(5) {
            0 if unit == "month" => self.rng.pick(&["date '2024-02-01'", "date '2024-03-01'"]).to_string(),
            1 | 2 => format!("date_trunc('{unit}', today('{}'))", self.zone()),
            _ => format!("date_trunc('{unit}', today('{}')) - {length}", self.zone()),
        };
        (start, unit, length)
    }

    /// One of many ways to say that a column is in a period
    fn in_period(&mut self, c: &str, t: Type, zone: &str, (start, unit, length): &(String, &str, &str)) -> String {
        let date = match t {
            Type::Date => c.to_string(),
            Type::Timestamp => format!("cast({c} as date)"),
            _ => format!("cast({c} at time zone '{zone}' as date)"),
        };
        let point = |day: String| format!("start_of_day({day}, '{zone}')");
        let next = format!("{start} + {length}");
        match self.rng.below(9) {
            0..3 => format!("date_trunc('{unit}', {date}) = {start}"),
            3 if t == Type::TimestampTz => format!("{c} >= {} and {c} <= {}", point(start.clone()), point(next)),
            4 | 5 if t == Type::TimestampTz => format!("{c} >= {} and {c} < {}", point(start.clone()), point(next)),
            // Until today
            6 => format!("{date} >= {start} and {date} <= today('{zone}')"),
            7 => format!("date_trunc('{unit}', {date}) = {start} and {date} < {next} - 1"),
            _ => format!("{date} >= {start} and {date} < {next}"),
        }
    }

    /// The conditions of a period for WHERE and for a contract. Usually they mean the same
    fn period(&mut self, cols: &[Column]) -> Option<(String, String)> {
        let times: Vec<Column> = cols
            .iter()
            .filter(|c| matches!(c.1, Type::Date | Type::Timestamp | Type::TimestampTz))
            .cloned()
            .collect();
        if times.is_empty() {
            return None;
        }
        let (c, t) = self.rng.pick(&times).clone();
        if self.rng.chance(50) {
            let (zone, start) = (self.zone(), self.start());
            let one = self.in_period(&c, t, zone, &start);
            let (zone, start) = if self.rng.chance(85) {
                (zone, start)
            } else {
                (self.zone(), self.start())
            };
            return Some((one, self.in_period(&c, t, zone, &start)));
        }
        let (zone, day) = (self.zone(), self.day());
        let one = self.on_day(&c, t, zone, &day);
        let (zone, day) = if self.rng.chance(85) {
            (zone, day)
        } else {
            (self.zone(), self.day())
        };
        Some((one, self.on_day(&c, t, zone, &day)))
    }

    fn cmp(&mut self) -> &'static str {
        self.rng.pick(&["=", "=", "=", ">", ">=", ">=", "<", "<=", "<>"])
    }

    fn source(&mut self, i: usize) -> (Table, String) {
        let cols: Vec<Column> = (0..2 + self.rng.below(3))
            .map(|c| (format!("c{c}"), if c == 0 { Type::Int } else { self.ty() }))
            .collect();
        let defs: Vec<String> = cols
            .iter()
            .map(|(n, t)| {
                let mut s = format!("{n} {}", t.name());
                if *t == Type::Int && self.rng.chance(35) {
                    // Also the table itself
                    s += &format!(" references s{} (c0)", self.rng.below(i + 1));
                }
                if self.rng.chance(45) {
                    s += " not null";
                }
                if self.rng.chance(35) {
                    s += &match self.rng.below(6) {
                        _ if *t == Type::Text && self.rng.chance(60) => {
                            let to = self.target();
                            match self.rng.below(4) {
                                0 => format!(" check ({n} is null or try_cast({n} as {to}) is not null)"),
                                1 if to != "date" => format!(" check (try_cast({n} as {to}) >= 0)"),
                                2 => format!(" check ({n} = 'a' or try_cast({n} as {to}) is not null)"),
                                _ => format!(" check (try_cast({n} as {to}) is not null)"),
                            }
                        }
                        0 => format!(" check ({n} is not null)"),
                        1 if t.is_numeric() => format!(" check ({n} between {} and 3)", self.num()),
                        3 | 4 if *t == Type::Text => " check (C in ('a', 'b'))".replace('C', n),
                        3 if *t == Type::Int => format!(" check ({n} in (1, 2, {}))", self.num()),
                        2 => format!(" check ({n} = {} or {n} >= {})", self.constant(*t), self.constant(*t)),
                        _ => {
                            let op = *self.rng.pick(&[">=", ">", "<=", "<>"]);
                            // Keep the lower bounds small, so that some values always satisfy them
                            // The lower bound of decimals is chosen so that ranges of products can also have bounds other than 0
                            let decimal = *t == Type::Decimal && self.rng.chance(60);
                            let v = if decimal {
                                "0.5".into()
                            } else if t.is_numeric() {
                                self.rng.pick(&["-2", "-1", "0"]).to_string()
                            } else {
                                self.constant(*t)
                            };
                            format!(" check ({n} {op} {v})")
                        }
                    };
                } else if self.rng.chance(25) {
                    // A rule across columns, such as "a cancelled order has no amount"
                    let (w, wt) = self.column(&cols, None).unwrap();
                    let when = format!("{w} {} {}", self.rng.pick(&["=", "<>", "<>"]), self.constant(wt));
                    s += &match self.rng.below(4) {
                        0 => format!(" check ({when} or {n} is not null)"),
                        1 => format!(" check ({when} or {n} = {})", self.constant(*t)),
                        _ => format!(" check ({n} is null or {when})"),
                    };
                }
                s
            })
            .collect();
        let grain = match self.rng.below(10) {
            0 => "unknown".to_string(),
            1..7 => "c0".into(),
            7 => "c1".into(),
            _ => "c0, c1".into(),
        };
        let name = format!("s{i}");
        let text = format!("source {name} from raw.t{i} ({}) grain {grain};\n", defs.join(", "));
        (
            Table {
                name,
                cols,
                bases: vec![],
                ranks: vec![],
            },
            text,
        )
    }

    /// Int columns that `references` can refer to
    fn targets(&mut self, scope: &[Table]) -> Vec<(String, String)> {
        let all: Vec<_> = scope
            .iter()
            .flat_map(|t| t.cols.iter().filter(|c| c.1 == Type::Int).map(|c| (t.name.clone(), c.0.clone())))
            .collect();
        if all.is_empty() {
            return all;
        }
        (0..4).map(|_| self.rng.pick(&all).clone()).collect()
    }

    fn function(&mut self, i: usize) -> String {
        let params: Vec<Type> = (0..1 + self.rng.below(2)).map(|_| self.ty()).collect();
        // Use parameters with the same names as columns, to find mix-ups
        let cols: Vec<Column> = params.iter().enumerate().map(|(i, t)| (format!("{{{i}}}"), *t)).collect();
        // Sometimes call a function created earlier
        let (mut body, returns) = match self.rng.below(4) {
            0 => self.call(&cols).unwrap_or_else(|| self.value(&cols)),
            _ => self.value(&cols),
        };
        if body.starts_with("case") && !body.contains(" else ") {
            // The expanded version gets an else null, so that it gives no warning about gaps
            body = format!("{CASE}{}", &body["case".len()..]);
        }
        let name = format!("f{i}");
        let names = ["c1", "c0"];
        let fill = |s: &str| (0..params.len()).fold(s.to_string(), |s, i| s.replace(&format!("{{{i}}}"), names[i]));
        let mut out: Vec<Column> = vec![("result".into(), returns)];
        out.extend(params.iter().zip(names).map(|(t, n)| (n.to_string(), *t)));
        let mut contract = String::new();
        for _ in 0..1 + self.rng.below(4) {
            let c = self.implication(&out, "result", returns);
            contract += &format!(" ensures {c}");
        }
        let list: Vec<_> = params.iter().zip(names).map(|(t, n)| format!("{n} {}", t.name())).collect();
        let text = format!(
            "function {name}({}) returns {}{contract} as {};\n",
            list.join(", "),
            returns.name(),
            fill(&choose(&body, false)).replace(CASE, "case")
        );
        let body = choose(&body, true);
        self.functions.push(Function {
            name,
            params,
            returns,
            body: match body.strip_prefix(CASE) {
                Some(b) => format!("case{} else null end", b.strip_suffix(" end").unwrap()),
                None => body,
            },
        });
        text
    }

    /// A function call. None if no column fits a parameter
    fn call(&mut self, cols: &[Column]) -> Option<Column> {
        if self.functions.is_empty() {
            return None;
        }
        let f = self.rng.below(self.functions.len());
        let mut args = vec![];
        for ty in self.functions[f].params.clone() {
            // An int can be passed to a decimal parameter
            let ty = if ty == Type::Decimal && self.rng.chance(40) {
                Type::Int
            } else {
                ty
            };
            let (c, _) = self.column(cols, Some(ty))?;
            args.push(if ty == Type::Int && self.rng.chance(30) {
                format!("{c} - 1")
            } else {
                c
            });
        }
        let f = &self.functions[f];
        // An argument may contain the text `{1}`, so replace it with another mark first
        let mut body = f.body.clone();
        for i in 0..args.len() {
            body = body.replace(&format!("{{{i}}}"), &format!("\u{4}{i}"));
        }
        for (i, a) in args.iter().enumerate() {
            body = body.replace(&format!("\u{4}{i}"), &format!("({a})"));
        }
        let [a, b, c] = CALL;
        Some((format!("{a}{}({}){b}({body}){c}", f.name, args.join(", ")), f.returns))
    }

    fn model(&mut self, i: usize, tables: &[Table]) -> (Table, String) {
        let mut scope = tables.to_vec();
        let mut ctes = vec![];
        for c in 0..self.rng.below(3) {
            // Use the same names in every model, to find mix-ups
            let (t, contract, sql) = self.relation(format!("x{c}"), &scope);
            ctes.push(format!("{} {contract} as ({sql})", t.name));
            scope.insert(0, t);
        }
        let (mut t, contract, sql) = self.relation(format!("m{i}"), &scope);
        t.bases.retain(|(b, _)| !b.starts_with('x'));
        let with = if ctes.is_empty() {
            String::new()
        } else {
            format!("with {} ", ctes.join(", "))
        };
        let stored = if self.rng.chance(25) { "materialization table " } else { "" };
        let text = format!("model {} {stored}{contract} as {with}{sql};\n", t.name);
        (t, text)
    }

    fn column(&mut self, cols: &[Column], ty: Option<Type>) -> Option<Column> {
        let c: Vec<_> = cols.iter().filter(|c| ty.is_none_or(|t| t == c.1)).cloned().collect();
        if c.is_empty() { None } else { Some(self.rng.pick(&c).clone()) }
    }

    /// A type that a text can be converted to. Mostly one type, so that checks and queries often match
    fn target(&mut self) -> &'static str {
        self.rng.pick(&["int", "int", "int", "decimal", "date", "date"])
    }

    /// A conversion. None if the type of the column has none
    fn cast(&mut self, c: &str, t: Type) -> Option<Column> {
        if t == Type::TimestampTz {
            let zone = self.rng.pick(&["UTC", "Asia/Tokyo"]);
            let local = format!("{c} at time zone '{zone}'");
            return Some(if self.rng.chance(60) {
                (format!("cast({local} as date)"), Type::Date)
            } else {
                (format!("({local})"), Type::Timestamp)
            });
        }
        if t == Type::Timestamp && self.rng.chance(30) {
            return Some((format!("({c} at time zone 'UTC')"), Type::TimestampTz));
        }
        if matches!(t, Type::Date | Type::Timestamp) && self.rng.chance(50) {
            let units: &[&str] = if t == Type::Date {
                &["year", "month"]
            } else {
                &["month", "day", "hour"]
            };
            return Some((format!("date_trunc('{}', {c})", self.rng.pick(units)), t));
        }
        let (to, ty) = match t {
            Type::Text => match self.target() {
                "int" => ("int", Type::Int),
                "decimal" => ("decimal", Type::Decimal),
                _ => ("date", Type::Date),
            },
            Type::Int if self.rng.chance(50) => ("decimal", Type::Decimal),
            Type::Int | Type::Date => ("text", Type::Text),
            Type::Timestamp => ("date", Type::Date),
            _ => return None,
        };
        let name = self.rng.pick(&["cast", "cast", "try_cast"]);
        Some((format!("{name}({c} as {to})"), ty))
    }

    /// A simple condition on a column
    fn condition(&mut self, cols: &[Column]) -> String {
        let (mut c, mut t) = self.column(cols, None).unwrap();
        if self.rng.chance(cast_chance(t, 40, 3))
            && let Some(x) = self.cast(&c, t)
        {
            (c, t) = x;
            // A contract cannot use `cast`, and conditions are also used in contracts
            c = c.replace("try_cast(", "cast(").replace("cast(", "try_cast(");
        }
        if self.rng.chance(8)
            && let Some(x) = self.scalar(cols, &c, t)
        {
            (c, t) = x;
        }
        if t == Type::Text && self.rng.chance(25) {
            let (like, pattern) = *self.rng.pick(&[
                ("like", "'a%'"),
                ("like", "'%a'"),
                ("like", "'%a%'"),
                ("like", "'_'"),
                ("like", "'a_%'"),
                ("like", "'%'"),
                ("like", "'a!%' escape '!'"),
                ("like", "'%!_%' escape '!'"),
                ("like", "'b'"),
                ("ilike", "'A%'"),
                ("ilike", "'%B'"),
            ]);
            return format!("{c} {}{like} {pattern}", self.rng.pick(&["", "", "not "]));
        }
        if self.rng.chance(6) {
            let d = self.column(cols, Some(t)).filter(|_| self.rng.chance(70));
            let d = d.map_or_else(|| self.constant(t), |x| x.0);
            return format!("{c} is {}distinct from {d}", self.rng.pick(&["", "not "]));
        }
        match self.rng.below(12) {
            0 => format!("{c} is not null"),
            1 => format!("{c} is null"),
            2 => format!("({} or {})", self.condition(cols), self.condition(cols)),
            3 => format!("not ({})", self.condition(cols)),
            4 => format!("{c} in ({}, {})", self.constant(t), self.constant(t)),
            5 if t.is_numeric() => format!("{c} between {} and {}", self.constant(t), self.constant(t)),
            6 | 7 => {
                let d = self.column(cols, Some(t)).map_or_else(|| self.fixed(t), |x| x.0);
                format!("{c} {} {d}", self.cmp())
            }
            _ => format!("{c} {} {}", self.cmp(), self.fixed(t)),
        }
    }

    /// A built-in function. None if there is none for the type
    fn scalar(&mut self, cols: &[Column], c: &str, t: Type) -> Option<Column> {
        let other = self.column(cols, Some(t)).filter(|_| self.rng.chance(60));
        let other = other.map_or_else(|| self.constant(t), |x| x.0);
        let any: &[&str] = &["greatest(C, D)", "least(C, D)", "nullif(C, D)", "greatest(C, D, C)"];
        let (own, to): (&[&str], Type) = match (t, self.rng.below(3)) {
            (Type::Int, 0) => (&["round(C, -1)", "round(C, -1)"], Type::Decimal),
            (Type::Int, _) => (&["abs(C)", "abs(C - D)", "(C % 3)", "(C % 2)", "(C % -2)", "round(C)"], t),
            (Type::Decimal, _) => (&["round(C)", "round(C, 1)", "round(C, -1)", "round(C * D, 1)", "abs(C)"], t),
            (Type::Text, _) => (
                &[
                    "lower(C)",
                    "upper(C)",
                    "upper(C)",
                    "trim(C)",
                    "(C || D)",
                    "(C || 'a' || D)",
                    "substring(C, 1, 1)",
                    "substring(C, 2)",
                ],
                t,
            ),
            (Type::Date, 0 | 1) => (&["(C - D)", "(C - D)", "(C + 1 - D)"], Type::Int),
            (Type::Date | Type::Timestamp, _) => (
                &[
                    "extract(year from C)",
                    "extract(quarter from C)",
                    "extract(month from C)",
                    "extract(day from C)",
                    "extract(isodow from C)",
                ],
                Type::Int,
            ),
            (Type::TimestampTz, _) => (any, t),
            _ => return None,
        };
        let (list, to) = if self.rng.chance(35) { (any, t) } else { (own, to) };
        Some((self.rng.pick(list).replace('C', c).replace('D', &other), to))
    }

    fn value(&mut self, cols: &[Column]) -> Column {
        if self.rng.chance(25)
            && let Some(x) = self.call(cols)
        {
            return x;
        }
        let (c, t) = self.column(cols, None).unwrap();
        if self.rng.chance(20)
            && let Some(x) = self.scalar(cols, &c, t)
        {
            return x;
        }
        if self.rng.chance(cast_chance(t, 50, 5))
            && let Some((x, ty)) = self.cast(&c, t)
        {
            return match self.rng.below(8) {
                // Places where the conditions before the cast matter
                0 => (format!("case when {} then {x} else null end", self.condition(cols)), ty),
                1 => (format!("case when {c} is null then null else {x} end"), ty),
                2 => (format!("coalesce({x}, {})", self.fixed(ty)), ty),
                _ => (x, ty),
            };
        }
        match self.rng.below(13) {
            0 => (format!("coalesce({c}, {})", self.fixed(t)), t),
            1 if t == Type::Date => (format!("{c} {} 1", self.rng.pick(&["+", "-"])), t),
            2 if t == Type::Date => (format!("start_of_day({c}, '{}')", self.zone()), Type::TimestampTz),
            1 if t == Type::Int => (format!("{c} + {}", self.num()), t),
            2 if t == Type::Int => {
                let (d, _) = self.column(cols, Some(t)).unwrap();
                (format!("{c} {} {d}", self.rng.pick(&["+", "-", "*"])), t)
            }
            3 if t == Type::Int => {
                let els = if self.rng.chance(60) {
                    format!(" else {}", self.num())
                } else {
                    String::new()
                };
                (
                    format!(
                        "case when {} then {} when {} then {c}{els} end",
                        self.condition(cols),
                        self.num(),
                        self.condition(cols)
                    ),
                    t,
                )
            }
            4 if t == Type::Int => (format!("-{c}"), t),
            // The form that assigns labels
            9 => (
                format!(
                    "case when {} then 'a' when {} then 'b' else '' end",
                    self.condition(cols),
                    self.condition(cols)
                ),
                Type::Text,
            ),
            // The form that lists all possible values (it may have gaps)
            11 if t != Type::Bool => {
                let (a, b) = (self.constant(t), self.constant(t));
                let els = if self.rng.chance(30) { " else 'c'" } else { "" };
                (
                    format!(
                        "case when {c} in ({a}, {b}) then 'a' when {c} = {} then 'b'{els} end",
                        self.constant(t)
                    ),
                    Type::Text,
                )
            }
            10 => (format!("case when {} then 0 else 1 end", self.condition(cols)), Type::Int),
            5 if matches!(t, Type::Int | Type::Decimal) && self.rng.chance(40) => {
                let (d, _) = self.column(cols, Some(t)).unwrap();
                (format!("{c} / {d}"), Type::Float)
            }
            5 if t.is_numeric() => (format!("{c} / 2"), Type::Float),
            6..=8 if t == Type::Decimal => {
                let (d, _) = self.column(cols, Some(t)).unwrap();
                (format!("{c} * {d}"), t)
            }
            _ => (c, t),
        }
    }

    /// An `exists` or `in`. Mostly on the first column of the other table, which is often its grain
    fn test(&mut self, cols: &[Column], scope: &[Table]) -> String {
        // Inside `exists`, a column that `using` combined needs its table name too
        let cols: Vec<Column> = cols.iter().filter(|c| c.0.contains('.')).cloned().collect();
        let cols = &cols[..];
        let t = scope[self.rng.below(scope.len())].clone();
        let mine: Vec<Column> = t.cols.iter().map(|(c, ty)| (format!("x.{c}"), *ty)).collect();
        let right = if self.rng.chance(70) {
            mine[0].clone()
        } else {
            self.rng.pick(&mine).clone()
        };
        let filter = self.rng.chance(35).then(|| self.condition(&mine));
        let left = if self.rng.chance(60) {
            let first: Vec<Column> = cols.iter().filter(|c| c.0.starts_with("t0.")).cloned().collect();
            self.column(&first, Some(right.1))
        } else {
            self.column(cols, Some(right.1))
        };
        let Some((left, _)) = left.or_else(|| self.column(cols, Some(right.1))) else {
            let all: Vec<Column> = cols.iter().chain(&mine).cloned().collect();
            let own = self.column(cols, None).unwrap().0;
            return format!(
                "exists (select * from {} x where {} and {own} is not null)",
                t.name,
                self.condition(&all)
            );
        };
        let and = |f: &Option<String>| f.as_ref().map_or(String::new(), |f| format!(" and {f}"));
        let only = |f: &Option<String>| f.as_ref().map_or(String::new(), |f| format!(" where {f}"));
        let (name, right) = (&t.name, right.0);
        match self.rng.below(10) {
            0..=2 => format!("exists (select 1 from {name} x where x.{} = {left}{})", &right[2..], and(&filter)),
            3 => format!(
                "exists (select 1 from {name} x where {right} is not distinct from {left}{})",
                and(&filter)
            ),
            4 | 5 => format!("not exists (select 1 from {name} x where {right} = {left}{})", and(&filter)),
            6..=8 => format!("{left} in (select {right} from {name} x{})", only(&filter)),
            _ => {
                // Without the conditions, sqpt must notice if there can be a NULL
                let set = if self.rng.chance(70) {
                    Some(format!("{right} is not null{}", and(&filter)))
                } else {
                    filter
                };
                let known = if self.rng.chance(70) {
                    format!("{left} is not null and ")
                } else {
                    String::new()
                };
                format!("{known}{left} not in (select {right} from {name} x{})", only(&set))
            }
        }
    }

    fn row_number(&mut self, cols: &[Column], tables: usize) -> String {
        format!("row_number() over ({})", self.over(cols, tables, true))
    }

    /// What is between the parentheses after `over`
    fn over(&mut self, cols: &[Column], tables: usize, sorted: bool) -> String {
        let keys: Vec<Column> = cols.iter().filter(|c| c.1 != Type::Float).cloned().collect();
        let mut partition = vec![];
        for _ in 0..*self.rng.pick(&[0, 1, 1, 1, 2]) {
            if let Some((c, t)) = self.column(&keys, None) {
                partition.push(if t == Type::Int && self.rng.chance(15) {
                    format!("{c} * {c}")
                } else {
                    c
                });
            }
        }
        if !sorted {
            return if partition.is_empty() {
                String::new()
            } else {
                format!("partition by {}", partition.join(", "))
            };
        }
        let mut order = vec![];
        for _ in 0..1 + self.rng.below(2) {
            let (c, t) = self.column(cols, None).unwrap();
            order.push(if t == Type::Int && self.rng.chance(15) {
                format!("{c} * {c}")
            } else {
                c
            });
        }
        // Adding the first column of every table, which is often the grain, usually makes the order unique
        if self.rng.chance(60) {
            order.extend((0..tables).map(|t| format!("t{t}.c0")));
        }
        let order: Vec<String> = order
            .into_iter()
            .map(|c| c + self.rng.pick(&["", "", " asc", " desc", " desc"]) + self.rng.pick(&["", "", " nulls first", " nulls last"]))
            .collect();
        let part = if partition.is_empty() {
            String::new()
        } else {
            format!("partition by {} ", partition.join(", "))
        };
        format!("{part}order by {}", order.join(", "))
    }

    /// A column with a function with `over`, and sometimes columns to compare it with
    fn window(&mut self, cols: &[Column], tables: usize) -> Vec<Column> {
        let numeric: Vec<Column> = cols.iter().filter(|c| matches!(c.1, Type::Int | Type::Decimal)).cloned().collect();
        let (any, any_type) = self.column(cols, None).unwrap();
        let (c, t) = self.column(&numeric, None).unwrap_or((any.clone(), any_type));
        let (call, ty) = match self.rng.below(14) {
            0..=2 => ("row_number()".into(), Type::Int),
            3 => ("rank()".into(), Type::Int),
            4 => ("dense_rank()".into(), Type::Int),
            5 | 6 => {
                let name = self.rng.pick(&["lag", "lead"]);
                let rest = match self.rng.below(4) {
                    0 | 1 => String::new(),
                    2 => ", 2".into(),
                    _ if matches!(any_type, Type::Int | Type::Decimal | Type::Float) => {
                        format!(", 1, {}", self.rng.pick(&["0", "1", "-1"]))
                    }
                    _ => format!(", 1, {}", self.constant(any_type)),
                };
                (format!("{name}({any}{rest})"), any_type)
            }
            7 => ("count(*)".into(), Type::Int),
            8 => (format!("count({any})"), Type::Int),
            9 => (format!("{}({any})", self.rng.pick(&["min", "max"])), any_type),
            10 if !numeric.is_empty() => (format!("avg({c})"), Type::Float),
            _ if !numeric.is_empty() => (format!("sum({c})"), t),
            _ => (format!("max({any})"), any_type),
        };
        let aggregate = ["sum", "count", "min", "max", "avg"].iter().any(|f| call.starts_with(f));
        let sorted = !aggregate || self.rng.chance(50);
        let mut over = self.over(cols, tables, sorted);
        if aggregate && sorted && self.rng.chance(50) {
            over += self.rng.pick(&[
                " rows between 1 preceding and current row",
                " rows 1 preceding",
                " rows between unbounded preceding and current row",
                " rows between 2 preceding and 1 preceding",
                " rows between 1 preceding and 1 following",
                " rows between current row and unbounded following",
                " rows between 1 following and 2 following",
            ]);
        }
        let filter = if aggregate && self.rng.chance(10) {
            format!(" filter (where {})", self.condition(cols))
        } else {
            String::new()
        };
        let x = format!("{call}{filter} over ({over})");
        let used = if call.contains(&c) { (c.clone(), t) } else { (any, any_type) };
        let number = matches!(ty, Type::Int | Type::Decimal);
        match self.rng.below(12) {
            // With the value of the current row, which a total is often at least as large as
            0..=2 if aggregate => vec![used, (x, ty)],
            3 if number && !numeric.is_empty() => vec![(format!("{c} - {x}"), if t == ty { t } else { Type::Decimal })],
            4 if number && !numeric.is_empty() => vec![(format!("{c} / nullif({x}, 0)"), Type::Float)],
            // What is known in the branch says nothing about the other rows
            5 | 6 => {
                let cond = match self.rng.below(3) {
                    0 => format!("{} is not null", used.0),
                    1 if number && used.1 == ty => format!("{} >= 0", used.0),
                    _ => self.condition(cols),
                };
                let other = self.constant(ty);
                vec![(format!("case when {cond} then {x} else {other} end"), ty)]
            }
            7 if ty != Type::Float => vec![(format!("coalesce({x}, {})", self.constant(ty)), ty)],
            _ => vec![(x, ty)],
        }
    }

    /// One SELECT in a `union`. The column types match `types`
    fn branch(&mut self, types: &[Type], nulls: bool, scope: &[Table]) -> String {
        // A SELECT with aggregates or joins can be used too, if the column types match
        for _ in 0..3 {
            let (t, _, sql) = self.select("x".into(), scope);
            if t.cols.iter().map(|c| c.1).eq(types.iter().copied()) && !is_inexact(&sql) {
                return sql;
            }
        }
        let t = scope[self.rng.below(scope.len())].clone();
        let cols: Vec<Column> = t.cols.iter().map(|(c, t)| (format!("t0.{c}"), *t)).collect();
        if let [Type::Decimal] = types
            && let Some((c, _)) = self.column(&cols, Some(Type::Decimal))
            && self.rng.chance(70)
        {
            return format!("select sum({c}) as c0 from {} t0", t.name);
        }
        let mut items = vec![];
        for (i, ty) in types.iter().enumerate() {
            let mut e = None;
            for _ in 0..4 {
                let (x, t) = self.value(&cols);
                // An int can be combined into a decimal column
                if t == *ty || (*ty == Type::Decimal && t == Type::Int) {
                    e = Some(x);
                    break;
                }
            }
            let column = self.column(&cols, Some(*ty)).map(|c| c.0).filter(|_| self.rng.chance(60));
            let e = match (column, e) {
                _ if nulls && self.rng.chance(10) => "null".into(),
                (Some(c), _) => c,
                (_, Some(x)) if self.rng.chance(70) => x,
                _ => self.constant(*ty),
            };
            items.push(format!("{e} as c{i}"));
        }
        let mut sql = format!("select {} from {} t0", items.join(", "), t.name);
        if self.rng.chance(50) {
            sql += &format!(" where {}", self.condition(&cols));
        }
        sql
    }

    fn union(&mut self, name: String, scope: &[Table]) -> (Table, String, String) {
        let types: Vec<Type> = (0..1 + self.rng.below(3))
            .map(|i| if i == 1 && self.rng.chance(40) { Type::Text } else { self.ty() })
            .collect();
        let words = [" union all ", " union all ", " union all ", " union ", " except ", " intersect "];
        let word = self.rng.pick(&words).to_string();
        let n = *self.rng.pick(&[2, 2, 2, 3]);
        let first = self.rng.below(n);
        let parts: Vec<String> = (0..n).map(|k| self.branch(&types, k != first, scope)).collect();
        let cols: Vec<Column> = types.iter().enumerate().map(|(i, t)| (format!("c{i}"), *t)).collect();
        let targets = self.targets(scope);
        let contract = self.contract(&cols, &[], &targets);
        let table = Table {
            name,
            cols,
            bases: vec![],
            ranks: vec![],
        };
        (table, contract, parts.join(&word))
    }

    fn full_join(&mut self, name: String, scope: &[Table]) -> (Table, String, String) {
        let tables = [0, 1].map(|_| scope[self.rng.below(scope.len())].clone());
        let of = |t: &Table, i: usize| -> Vec<Column> { t.cols.iter().map(|(c, ty)| (format!("t{i}.{c}"), *ty)).collect() };
        let (left, right) = (of(&tables[0], 0), of(&tables[1], 1));
        // The pairs of columns in ON
        let mut keys: Vec<(Column, Column)> = vec![];
        for _ in 0..*self.rng.pick(&[1, 1, 2]) {
            let y = if self.rng.chance(70) {
                right[0].clone()
            } else {
                self.rng.pick(&right).clone()
            };
            let first = left[0].1 == y.1 && self.rng.chance(60);
            let x = if first {
                Some(left[0].clone())
            } else {
                self.column(&left, Some(y.1))
            };
            keys.extend(x.map(|x| (x, y)));
        }
        if keys.is_empty() {
            return self.select(name, scope);
        }
        let using = keys.len() == 1 && keys[0].0.0 == "t0.c0" && keys[0].1.0 == "t1.c0" && self.rng.chance(40);
        let on = if using {
            "using (c0)".into()
        } else {
            let on: Vec<String> = keys.iter().map(|(x, y)| format!("{} = {}", x.0, y.0)).collect();
            format!("on {}", on.join(" and "))
        };
        let mut from = format!("from {} t0 full join {} t1 {on}", tables[0].name, tables[1].name);
        let mut all: Vec<Column> = left.iter().chain(&right).cloned().collect();
        if !using && self.rng.chance(25) {
            let t = scope[self.rng.below(scope.len())].clone();
            let more = of(&t, 2);
            all.extend(more.clone());
            let kind = self.rng.pick(&["join", "left join"]).to_string();
            let on = match self.column(&left, Some(more[0].1)) {
                Some(l) => format!("coalesce({}, {}) = {}", l.0, self.constant(l.1), more[0].0),
                None => self.condition(&all),
            };
            from += &format!(" {kind} {} t2 on {on}", t.name);
        }
        let mut items: Vec<Column> = vec![];
        for (x, y) in &keys {
            if self.rng.chance(80) {
                items.push(match self.rng.below(4) {
                    _ if using => ("c0".into(), x.1),
                    0 => (format!("coalesce({}, {})", y.0, x.0), x.1),
                    _ => (format!("coalesce({}, {})", x.0, y.0), x.1),
                });
            }
        }
        for _ in 0..1 + self.rng.below(3) {
            let v = match self.rng.below(5) {
                0 => {
                    let (x, t) = self.rng.pick(&left).clone();
                    let other = self.column(&right, Some(t)).map_or(self.constant(t), |c| c.0);
                    (format!("coalesce({x}, {other})"), t)
                }
                1 | 2 => self.rng.pick(&all).clone(),
                _ => self.value(&all),
            };
            items.push(v);
        }
        if items.iter().all(|i| is_inexact(&i.0)) {
            items.push(all[0].clone());
        }
        let mut filter = " where";
        if self.rng.chance(25) {
            from += &format!("{filter} {}", self.condition(&all));
            filter = " and";
        }
        if self.rng.chance(10) {
            from += &format!("{filter} {}", self.test(&all, scope));
        }
        let out: Vec<Column> = items.iter().enumerate().map(|(i, (_, t))| (format!("c{i}"), *t)).collect();
        let list: Vec<String> = items.iter().zip(&out).map(|(i, o)| format!("{} as {}", i.0, o.0)).collect();
        let mut bases = vec![];
        for t in &tables {
            let numbers = t.cols.iter().filter(|c| matches!(c.1, Type::Int | Type::Decimal));
            bases.extend(numbers.map(|c| (t.name.clone(), c.0.clone())));
        }
        let targets = self.targets(scope);
        let contract = self.contract(&out, &bases, &targets);
        let exact = items.iter().zip(out).filter(|(i, _)| !is_inexact(&i.0));
        let table = Table {
            name,
            cols: exact.map(|(_, o)| o).collect(),
            bases: vec![],
            ranks: vec![],
        };
        (table, contract, format!("select {} {from}", list.join(", ")))
    }

    fn relation(&mut self, name: String, scope: &[Table]) -> (Table, String, String) {
        if self.rng.chance(25) {
            self.union(name, scope)
        } else if self.rng.chance(12) {
            self.full_join(name, scope)
        } else {
            self.select(name, scope)
        }
    }

    fn select(&mut self, name: String, scope: &[Table]) -> (Table, String, String) {
        let n = *self.rng.pick(&[1, 1, 2, 2, 2, 3]);
        let mut from = String::new();
        let mut cols: Vec<Column> = vec![];
        let mut head = None;
        let mut last: Vec<Column> = vec![];
        // A condition that keeps only rows with number 1
        let mut first = vec![];
        for i in 0..n {
            // Use the first (newest) table more often
            let k = if self.rng.chance(40) { 0 } else { self.rng.below(scope.len()) };
            let t = scope[k].clone();
            let alias = format!("t{i}");
            let mine: Vec<Column> = t.cols.iter().map(|(c, ty)| (format!("{alias}.{c}"), *ty)).collect();
            let rank = t.ranks.first().filter(|_| self.rng.chance(60)).map(|c| format!("{alias}.{c} = 1"));
            if i == 0 {
                from = format!("from {} {alias}", t.name);
                head = Some(t);
            } else {
                let kind = *self.rng.pick(&["join", "left join", "left join", "left join", "cross join"]);
                from += &format!(" {kind} {} {alias}", t.name);
                let same = |c: &Column| c.0.ends_with(".c0") && c.1 == Type::Int;
                if n == 2 && kind != "cross join" && same(&mine[0]) && same(&cols[0]) && self.rng.chance(12) {
                    from += " using (c0)";
                    cols.push(("c0".into(), Type::Int));
                } else if kind != "cross join" {
                    let mut on = vec![];
                    for _ in 0..1 + self.rng.below(3) {
                        // Join on the first column of the right side, which is often the grain
                        let right = if self.rng.chance(60) {
                            mine[0].clone()
                        } else {
                            self.rng.pick(&mine).clone()
                        };
                        let all: Vec<Column> = cols.iter().chain(&mine).cloned().collect();
                        on.push(match self.rng.below(10) {
                            0 => format!("{} = {}", right.0, self.constant(right.1)),
                            1 => format!("{} = {}", right.0, self.column(&mine, Some(right.1)).unwrap().0),
                            2 => self.condition(&all),
                            3 => self.condition(&cols),
                            4 => match self.column(&cols, Some(right.1)) {
                                Some(l) => format!("{} is not distinct from {}", l.0, right.0),
                                None => self.condition(&all),
                            },
                            _ => match self.column(&cols, Some(right.1)) {
                                Some(l) => format!("{} = {}", l.0, right.0),
                                None => self.condition(&all),
                            },
                        });
                    }
                    if let Some(r) = &rank
                        && self.rng.chance(60)
                    {
                        on.push(r.clone());
                    }
                    from += &format!(" on {}", on.join(" and "));
                }
            }
            first.extend(rank);
            last = mine.clone();
            cols.extend(mine);
        }
        let head = head.unwrap();
        let mut filter = " where";
        // Contracts that the query uses exactly some rows of the first table
        let mut all = vec![];
        let own: Vec<Column> = cols.iter().filter(|c| c.0.starts_with("t0.")).cloned().collect();
        if self.rng.chance(50)
            && let Some((condition, wanted)) = self.period(&own)
        {
            all.push(wanted);
            from += &format!("{filter} {condition}");
            filter = " and";
        }
        if !first.is_empty() && self.rng.chance(70) {
            from += &format!("{filter} {}", first.join(" and "));
            filter = " and";
        }
        if self.rng.chance(35) {
            let mut condition = self.condition(&cols);
            if self.rng.chance(50) {
                condition = condition.replace("try_cast(", "cast(");
            }
            from += &format!("{filter} {condition}");
            let condition = condition.replace(" cast(", " try_cast(").replace("(cast(", "(try_cast(");
            all.push(if condition.starts_with("cast(") {
                format!("try_{condition}")
            } else {
                condition
            });
            if self.rng.chance(40) {
                from += &format!(" and {}", self.condition(&cols));
            }
            filter = " and";
        }
        if self.rng.chance(20) {
            for _ in 0..*self.rng.pick(&[1, 1, 1, 2]) {
                from += &format!("{filter} {}", self.test(&cols, scope));
                filter = " and";
            }
        }
        // A form where a case in the key returns the same value for different conditions, so one group has rows from different branches
        let ints: Vec<Column> = cols.iter().filter(|c| c.1 == Type::Int).cloned().collect();
        if !ints.is_empty() && self.rng.chance(5) {
            let c = self.rng.pick(&ints).0.clone();
            let (above, below) = (self.num(), self.num());
            let key = format!("case when {c} > {above} then 1 when {c} < {below} then 1 else 0 end");
            let out: Vec<Column> = ["c0", "c1", "c2"].map(|n| (n.to_string(), Type::Int)).to_vec();
            let sql = format!("select {key} as c0, min({c}) as c1, max({c}) as c2 {from} group by {key}");
            let mut contract = self.contract(&out, &[], &[]);
            // True in every branch, but not in a group with rows from both
            contract += &format!(" ensures c0 = 1 and c1 <= {above} implies c2 < {below}");
            return (
                Table {
                    name,
                    cols: out,
                    bases: vec![],
                    ranks: vec![],
                },
                contract,
                sql,
            );
        }
        // A product whose smallest value has more decimal places than its parts, so rounding it can break the contract
        let decimals: Vec<Column> = cols.iter().filter(|c| c.1 == Type::Decimal).cloned().collect();
        if !decimals.is_empty() && self.rng.chance(2) {
            let (a, b) = (self.rng.pick(&decimals).0.clone(), self.rng.pick(&decimals).0.clone());
            let table = Table {
                name,
                cols: vec![("c0".into(), Type::Decimal)],
                bases: vec![],
                ranks: vec![],
            };
            let sql = format!("select {a} * {b} as c0 {from}{filter} {a} >= 0.5 and {b} >= 0.5");
            return (table, "grain c0 tested because 'random' ensures c0 >= 0.25".into(), sql);
        }
        // A discount, where the signs and the limits of both factors matter
        let numbers: Vec<Column> = cols.iter().filter(|c| matches!(c.1, Type::Int | Type::Decimal)).cloned().collect();
        if !numbers.is_empty() && self.rng.chance(4) {
            let ((a, t), (b, u)) = (self.rng.pick(&numbers).clone(), self.rng.pick(&numbers).clone());
            let to = if t == Type::Int && u == Type::Int {
                Type::Int
            } else {
                Type::Decimal
            };
            let one = self.rng.pick(&["1", "1", "2", "0.5"]).to_string();
            let to = if one == "0.5" { Type::Decimal } else { to };
            let mut limits = vec![];
            for limit in [
                format!("{a} {} 0", self.rng.pick(&[">=", ">=", ">", "<="])),
                format!("{b} >= {}", self.rng.pick(&["0", "0", "-1"])),
                format!("{b} {} {one}", self.rng.pick(&["<=", "<"])),
            ] {
                if self.rng.chance(85) {
                    limits.push(limit);
                }
            }
            let limits = if limits.is_empty() {
                String::new()
            } else {
                format!("{filter} {}", limits.join(" and "))
            };
            let table = Table {
                name,
                cols: vec![("c0".into(), to), ("c1".into(), to), ("c2".into(), t), ("c3".into(), to)],
                bases: vec![],
                ranks: vec![],
            };
            let sql = format!("select {a} * ({one} - {b}) as c0, {one} * {a} - {b} * {a} as c1, {a} as c2, {a} * {b} as c3 {from}{limits}");
            let claims = [
                "c0 <= c2", "c0 >= c2", "c0 = c1", "c1 >= 0", "c1 <= 0", "c1 > 0", "c3 <= c2", "c3 >= c2", "c0 <= c3",
            ];
            let claims: String = claims.iter().map(|c| format!(" ensures {c}")).collect();
            return (table, format!("grain c0 tested because 'random'{claims}"), sql);
        }
        // A joined key that can be NULL both in a real row and in a row without a match
        if n == 2 && self.rng.chance(4) {
            let (left, right) = (
                scope[self.rng.below(scope.len())].clone(),
                scope[self.rng.below(scope.len())].clone(),
            );
            let key = right.cols[0].clone();
            let same: Vec<Column> = left.cols.iter().filter(|c| c.1 == key.1).cloned().collect();
            if !same.is_empty() {
                let (x, op) = (
                    self.rng.pick(&same).0.clone(),
                    self.rng.pick(&["is not distinct from", "="]).to_string(),
                );
                let picked = &right.cols[..2.min(right.cols.len())];
                let out: Vec<Column> = picked.iter().enumerate().map(|(i, c)| (format!("c{i}"), c.1)).collect();
                let items: Vec<String> = picked.iter().zip(&out).map(|(c, o)| format!("t1.{} as {}", c.0, o.0)).collect();
                let sql = format!(
                    "select distinct {} from {} t0 left join {} t1 on t0.{x} {op} t1.{}",
                    items.join(", "),
                    left.name,
                    right.name,
                    key.0
                );
                let contract = "grain c0".to_string();
                let table = Table {
                    name,
                    cols: out,
                    bases: vec![],
                    ranks: vec![],
                };
                return (table, contract, sql);
            }
        }
        // Also create forms that select only columns of the joined table
        let usable = if self.rng.chance(25) { last } else { cols.clone() };
        let mut items: Vec<Column> = vec![];
        let mut distinct = "";
        let mut tail = String::new();
        let shape = self.rng.below(10);
        let numeric: Vec<Column> = cols.iter().filter(|c| c.1.is_numeric()).cloned().collect();
        let head_numeric: Vec<Column> = numeric.iter().filter(|c| c.0.starts_with("t0.")).cloned().collect();
        let agg = |g: &mut Self| -> Column {
            let pool = if !head_numeric.is_empty() && g.rng.chance(60) {
                &head_numeric
            } else {
                &numeric
            };
            let Some((c, t)) = g.column(pool, None) else {
                return ("count(*)".into(), Type::Int);
            };
            if let Some((x, _)) = g.column(&cols, Some(Type::Text))
                && g.rng.chance(25)
            {
                let desc = g.rng.pick(&["", " desc"]).to_string();
                let by = match g.rng.below(4) {
                    0 => x.clone(),
                    1 => format!("{}, {}", g.rng.pick(&cols).0, g.rng.pick(&cols).0),
                    _ => g.rng.pick(&cols).0.clone(),
                };
                let filter = if g.rng.chance(20) {
                    format!(" filter (where {})", g.condition(&cols))
                } else {
                    String::new()
                };
                let sql = if g.rng.chance(25) {
                    format!("string_agg(distinct {x}, ', ' order by {x}{desc}){filter}")
                } else {
                    format!("string_agg({x}, '-' order by {by}{desc}){filter}")
                };
                return (sql, Type::Text);
            }
            let any = g.column(&cols, None).unwrap();
            if g.rng.chance(15) {
                let when = g.condition(&cols);
                let (f, ty) = match g.rng.below(6) {
                    0 | 1 => ("count(*)".to_string(), Type::Int),
                    2 => (format!("count(distinct {c})"), Type::Int),
                    3 => (format!("max({c})"), t),
                    _ => (format!("sum({c})"), t),
                };
                return (format!("{f} filter (where {when})"), ty);
            }
            // A sum in DuckDB has many digits before the decimal point, so it has no room for many decimal places
            if t == Type::Decimal && g.rng.chance(70) {
                let (d, _) = g.column(pool, Some(t)).unwrap();
                let form = g.rng.pick(&[
                    "coalesce(sum(C), 0.125)",
                    "coalesce(sum(C * D), sum(C))",
                    "greatest(sum(C), min(C * D))",
                    "least(sum(C), sum(D), 0.125)",
                    "case when count(*) > 1 then sum(C) else sum(C * D) end",
                ]);
                return (form.replace('C', &c).replace('D', &d), t);
            }
            match g.rng.below(11) {
                0 => ("count(*)".into(), Type::Int),
                1 => (format!("count({c})"), Type::Int),
                2 => (format!("count(distinct {c})"), Type::Int),
                3 => (format!("min({c})"), t),
                4 => (format!("max({c})"), t),
                5 => (format!("avg({c})"), Type::Float),
                // min / max of types other than numbers (for bool, the function depends on the dialect)
                9 => (format!("min({})", any.0), any.1),
                10 => (format!("max({})", any.0), any.1),
                6 => (format!("sum(distinct {c})"), t),
                _ => (format!("sum({c})"), t),
            }
        };
        match shape {
            0..4 => {
                for _ in 0..1 + self.rng.below(3) {
                    items.push(self.value(&usable));
                }
            }
            4 | 5 => {
                distinct = "distinct ";
                for _ in 0..1 + self.rng.below(3) {
                    items.push(self.value(&usable));
                }
            }
            6 => {
                for _ in 0..1 + self.rng.below(2) {
                    items.push(agg(self));
                }
            }
            _ => {
                let mut keys = vec![];
                for _ in 0..1 + self.rng.below(2) {
                    let k = self.value(&usable);
                    if k.0.starts_with('t')
                        || k.0.starts_with(CALL[0])
                        || k.0.starts_with("coalesce")
                        || k.0.starts_with("cast")
                        || k.0.starts_with("case")
                    {
                        keys.push(k);
                    }
                }
                if keys.is_empty() {
                    keys.push(self.column(&usable, None).unwrap());
                }
                tail = format!(" group by {}", keys.iter().map(|k| k.0.as_str()).collect::<Vec<_>>().join(", "));
                items.extend(keys.iter().filter(|_| self.rng.chance(85)).cloned().collect::<Vec<_>>());
                for _ in 0..1 + self.rng.below(2) {
                    items.push(agg(self));
                }
                if self.rng.chance(40) {
                    items.extend(self.related(&cols));
                }
                if self.rng.chance(20) {
                    let (a, t) = agg(self);
                    tail += &format!(" having {a} {} {}", self.cmp(), self.constant(t));
                }
                if self.rng.chance(15) {
                    distinct = "distinct ";
                }
            }
        }
        if shape < 6 && self.rng.chance(25) {
            let window = self.window(&usable, n);
            items.extend(window);
        }
        let ranked = items.last().filter(|i| is_number(&i.0)).map(|_| items.len() - 1);
        if shape < 6 && self.rng.chance(12) {
            let number = match ranked {
                Some(i) if self.rng.chance(50) => format!("c{i}"),
                _ => {
                    let number = self.row_number(&usable, n);
                    let number = match self.rng.below(10) {
                        0 => number.replacen("row_number", "rank", 1),
                        1 => number.replacen("row_number", "dense_rank", 1),
                        _ => number,
                    };
                    // The keys alone are the grain only if they are in the output
                    if let Some((_, keys)) = number.split_once("(partition by ").filter(|_| self.rng.chance(60)) {
                        let key = keys.split([' ', ',']).next().unwrap();
                        if let Some(c) = usable.iter().find(|c| c.0 == key) {
                            items.insert(0, c.clone());
                        }
                    }
                    number
                }
            };
            tail = format!(
                " qualify {number} {}",
                self.rng.pick(&["= 1", "= 1", "= 1", "<= 1", "<= 2", "< 3", "= 2", "> 1"])
            );
        }
        if items.iter().all(|i| is_inexact(&i.0)) {
            items.push(if shape < 6 {
                usable[0].clone()
            } else {
                ("count(*)".into(), Type::Int)
            });
        }
        let out: Vec<Column> = items.iter().enumerate().map(|(i, (_, t))| (format!("c{i}"), *t)).collect();
        let sql = format!(
            "select {distinct}{} {from}{tail}",
            items
                .iter()
                .enumerate()
                .map(|(i, (e, _))| format!("{e} as c{i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut bases = head.bases.clone();
        bases.extend(
            head.cols
                .iter()
                .filter(|c| matches!(c.1, Type::Int | Type::Decimal))
                .map(|c| (head.name.clone(), c.0.clone())),
        );
        let targets = self.targets(scope);
        let mut contract = self.contract(&out, &bases, &targets);
        if !tail.contains(" having ") && !tail.contains(" qualify ") {
            let mut wanted = vec![String::new()];
            // A contract can only use columns of the first table
            wanted.extend(
                all.iter()
                    .filter(|c| !["t1.", "t2."].iter().any(|t| c.contains(t)))
                    .map(|c| format!(" where {c}")),
            );
            wanted.extend(
                (all.len() == 2)
                    .then(|| format!(" where {} and {}", all[0], all[1]))
                    .filter(|c| !c.contains("t1.") && !c.contains("t2.")),
            );
            for w in wanted {
                let claim = format!("all {}{}", head.name, w.replace("t0.", ""));
                contract += &if self.rng.chance(6) {
                    format!(" tested {claim} because 'random'")
                } else {
                    format!(" ensures {claim}")
                };
            }
        }
        let ranks = items
            .iter()
            .zip(&out)
            .filter(|(i, _)| is_number(&i.0))
            .map(|(_, o)| o.0.clone())
            .collect();
        let exact = items.iter().zip(out).filter(|(i, _)| !is_inexact(&i.0));
        (
            Table {
                name,
                cols: exact.map(|(_, o)| o).collect(),
                bases,
                ranks,
            },
            contract,
            sql,
        )
    }

    /// Aggregates of the same rows that are often in a known order, or add up
    fn related(&mut self, cols: &[Column]) -> Vec<Column> {
        let numeric: Vec<Column> = cols.iter().filter(|c| matches!(c.1, Type::Int | Type::Decimal)).cloned().collect();
        let Some((c, t)) = self.column(&numeric, None) else { return vec![] };
        let (d, _) = self.column(&numeric, Some(t)).unwrap();
        let cond = self.condition(cols);
        let part = format!("sum(case when {cond} then {c} else 0 end)");
        let rate = format!("count(case when {cond} then 1 end)");
        let same = |l: Vec<String>, t: Type| l.into_iter().map(|x| (x, t)).collect::<Vec<_>>();
        match self.rng.below(6) {
            0 => same(
                vec![part, format!("sum(case when {cond} then 0 else {c} end)"), format!("sum({c})")],
                t,
            ),
            1 => same(
                vec![rate, format!("count(distinct {c})"), format!("count({c})"), "count(*)".into()],
                Type::Int,
            ),
            2 => same(
                vec![format!("min({c})"), format!("max({c})"), format!("min({d})"), format!("max({d})")],
                t,
            ),
            3 => same(vec![format!("sum({c})"), format!("sum({d})"), format!("sum({c} + {d})")], t),
            4 => same(vec![format!("{part} / sum({c})"), format!("sum({c}) / sum({d})")], Type::Float),
            _ => same(vec![format!("{rate} / count(*)"), format!("avg({c})")], Type::Float),
        }
    }

    /// Contracts that compare columns with each other
    fn comparisons(&mut self, out: &[Column]) -> Vec<String> {
        let mut claims = vec![];
        let mut add = |g: &mut Self, all: &[&str], claim: String| {
            claims.push(if g.rng.chance(60) {
                let set: Vec<_> = all.iter().map(|c| format!("{c} is not null")).collect();
                format!("{} implies {claim}", set.join(" and "))
            } else {
                claim
            });
        };
        for (i, (a, t)) in out.iter().enumerate() {
            for (b, u) in &out[i + 1..] {
                if t != u || matches!(t, Type::Float | Type::Bool) {
                    continue;
                }
                for _ in 0..2 {
                    let op = self.rng.pick(&["<=", "<=", ">=", ">=", "<", ">", "=", "<>"]).to_string();
                    add(self, &[a, b], format!("{a} {op} {b}"));
                }
            }
        }
        let exact: Vec<&Column> = out.iter().filter(|c| matches!(c.1, Type::Int | Type::Decimal)).collect();
        for w in exact.windows(3) {
            let op = self.rng.pick(&["=", "=", "<=", ">="]).to_string();
            add(
                self,
                &[&w[0].0, &w[1].0, &w[2].0],
                format!("{} + {} {op} {}", w[0].0, w[1].0, w[2].0),
            );
        }
        for (c, _) in out.iter().filter(|c| c.1 == Type::Float) {
            for claim in ["<= 1", ">= 0", "<= 0", ">= 1", "> 0"] {
                add(self, &[c], format!("{c} {claim}"));
            }
        }
        claims
    }

    /// `condition implies contract`
    fn implication(&mut self, out: &[Column], c: &str, t: Type) -> String {
        let (w, wt) = self.column(out, None).unwrap();
        let when = match self.rng.below(4) {
            0 => self.condition(out),
            1 => format!("{w} {} {}", self.cmp(), self.constant(wt)),
            _ => format!("{w} = {}", self.constant(wt)),
        };
        let then = match self.rng.below(7) {
            5 | 6 => format!("{c} is null"),
            0 | 1 => format!("{c} is not null"),
            2 if t == Type::Text => format!("{c} = {}", self.constant(t)),
            _ if t == Type::Text => format!("{c} in ({}, {})", self.constant(t), self.constant(t)),
            3 | 4 if matches!(t, Type::Date | Type::Timestamp | Type::TimestampTz) => {
                format!("{c} {} {}", self.rng.pick(&[">=", "<", "="]), self.fixed(t))
            }
            _ if !t.is_numeric() => format!("{c} is not null"),
            2 => format!("({c} is null or {c} >= {})", self.num()),
            _ => format!("{c} {} {}", self.rng.pick(&["=", ">=", ">=", "<=", ">"]), self.num()),
        };
        format!("{when} implies {then}")
    }

    fn contract(&mut self, out: &[Column], bases: &[(String, String)], targets: &[(String, String)]) -> String {
        let mut g = self.rng.pick(out).0.clone();
        if out.len() > 1 && self.rng.chance(30) {
            g = "c0, c1".into();
        }
        let mut s = format!("grain {g}");
        if self.rng.chance(20) {
            s += " tested because 'random'";
        }
        for x in self.comparisons(out) {
            s += &format!(" ensures {x}");
        }
        for (c, t) in out {
            let mut claims = vec![format!("{c} is not null"), format!("{c} is null")];
            if t.is_numeric() {
                for _ in 0..2 {
                    // 0.25 is 0.5 * 0.5. In the test that rounds to 1 decimal place, this bound is violated if rounding is ignored
                    let v = if *t == Type::Decimal && self.rng.chance(50) {
                        "0.25".into()
                    } else {
                        self.num()
                    };
                    claims.push(format!("{c} {} {}", self.rng.pick(&[">=", ">=", ">", "<=", "<", "="]), v));
                }
            }
            if matches!(t, Type::Int | Type::Decimal) {
                for (b, bc) in bases {
                    claims.push(format!("sum({c}) = sum({b}.{bc})"));
                }
            }
            if *t == Type::Int {
                for (b, bc) in targets {
                    claims.push(format!("{c} {} {b} ({bc})", self.rng.pick(&["references", "covers"])));
                }
            }
            if *t != Type::Float {
                claims.push(format!("{c} <> {}", self.constant(*t)));
            }
            if matches!(t, Type::Int | Type::Decimal) {
                claims.push(format!("{c} between {} and {}", self.num(), self.num()));
            }
            if matches!(t, Type::Text | Type::Int) {
                for null in [String::new(), format!("{c} is null or ")] {
                    claims.push(format!("{null}{c} in ({}, {})", self.constant(*t), self.constant(*t)));
                }
            }
            if t.is_numeric() {
                claims.push(format!(
                    "{c} is null or {c} {} {}",
                    self.rng.pick(&[">=", ">=", ">", "<="]),
                    self.num()
                ));
            }
            if matches!(t, Type::Date | Type::Timestamp | Type::TimestampTz) {
                for _ in 0..3 {
                    claims.push(format!("{c} {} {}", self.rng.pick(&[">=", "<", "<=", "=", ">"]), self.fixed(*t)));
                }
            }
            for _ in 0..3 {
                claims.push(self.implication(out, c, *t));
            }
            for x in claims {
                s += &if self.rng.chance(6) {
                    format!(" tested {x} because 'random'")
                } else {
                    format!(" ensures {x}")
                };
            }
        }
        s
    }
}
