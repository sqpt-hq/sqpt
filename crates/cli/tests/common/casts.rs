// The texts that `try_cast` converts, with the results as SQL constants. The tests on DuckDB and PostgreSQL share this list.
// (text, int, decimal, date)
const CASTS: &[(&str, &str, &str, &str)] = &[
    ("12", "12", "12", "null"),
    ("-12", "-12", "-12", "null"),
    ("007", "7", "7", "null"),
    ("-0", "0", "0", "null"),
    ("12.50", "null", "12.5", "null"),
    ("-0.000000001", "null", "-0.000000001", "null"),
    ("0.0000000001", "null", "null", "null"),
    ("999999999999999999", "999999999999999999", "999999999999999999", "null"),
    ("999999999999999999.999999999", "null", "999999999999999999.999999999", "null"),
    ("1000000000000000000", "null", "null", "null"),
    ("0000000000000000001", "null", "null", "null"),
    ("2026-01-05", "null", "null", "date '2026-01-05'"),
    ("2024-02-29", "null", "null", "date '2024-02-29'"),
    ("0001-01-01", "null", "null", "date '0001-01-01'"),
    ("9999-12-31", "null", "null", "date '9999-12-31'"),
    ("2026-02-29", "null", "null", "null"),
    ("2026-13-01", "null", "null", "null"),
    ("2026-00-10", "null", "null", "null"),
    ("0000-01-01", "null", "null", "null"),
    ("2026-1-5", "null", "null", "null"),
    ("2026/01/05", "null", "null", "null"),
    ("20260105", "20260105", "20260105", "null"),
    ("2026-01-05 10:00:00", "null", "null", "null"),
    ("today", "null", "null", "null"),
    ("infinity", "null", "null", "null"),
    ("", "null", "null", "null"),
    ("-", "null", "null", "null"),
    (".", "null", "null", "null"),
    (".5", "null", "null", "null"),
    ("5.", "null", "null", "null"),
    ("+5", "null", "null", "null"),
    ("--5", "null", "null", "null"),
    (" 5", "null", "null", "null"),
    ("5 ", "null", "null", "null"),
    ("5\n", "null", "null", "null"),
    ("2026-01-05\n", "null", "null", "null"),
    ("1e3", "null", "null", "null"),
    ("1_000", "null", "null", "null"),
    ("1,000", "null", "null", "null"),
    ("0x1F", "null", "null", "null"),
    ("NaN", "null", "null", "null"),
    ("true", "null", "null", "null"),
    ("٣", "null", "null", "null"),
];

/// SQL that creates `{raw}.texts` and `{raw}.want`
pub fn cast_tables(raw: &str) -> String {
    let rows = |f: &dyn Fn(usize) -> String| (0..CASTS.len()).map(|i| format!("({i}, {})", f(i))).collect::<Vec<_>>().join(", ");
    format!(
        "create table {raw}.texts (id int, t text); insert into {raw}.texts values {};
         create table {raw}.want (id int, i bigint, d decimal(28, 9), a date); insert into {raw}.want values {};",
        rows(&|i| format!("'{}'", CASTS[i].0)),
        rows(&|i| format!("{}, {}, {}", CASTS[i].1, CASTS[i].2, CASTS[i].3)),
    )
}

/// `back` converts the results to text again
pub fn cast_models(raw: &str) -> String {
    format!(
        "source texts from {raw}.texts (id int not null, t text not null) grain id;
         model converted grain id as
         select id, try_cast(t as int) as i, try_cast(t as decimal) as d, try_cast(t as date) as a from texts;
         model back grain id as
         select id, cast(i as text) as i, cast(a as text) as a, cast(i as decimal) as i_as_d from converted;"
    )
}

/// The rows where the database and the list differ
pub fn cast_differences(raw: &str) -> String {
    format!(
        "select w.id from {raw}.want w left join converted c on c.id = w.id
         where w.i is distinct from c.i or w.d is distinct from c.d or w.a is distinct from c.a
         union all
         select w.id from {raw}.want w left join back b on b.id = w.id left join {raw}.texts t on t.id = w.id
         where b.i is distinct from cast(w.i as text) or b.a is distinct from case when w.a is not null then t.t end or b.i_as_d is distinct from w.i"
    )
}

/// Points in time around midnight in Tokyo and around the change of clocks in New York
pub fn time_table(raw: &str) -> String {
    format!(
        "create table {raw}.times (id int, \"at\" timestamptz); insert into {raw}.times values
         (1, timestamptz '2026-01-01 14:59:59.999999+00:00'), (2, timestamptz '2026-01-01 15:00:00+00:00'),
         (3, timestamptz '2026-11-01 05:30:00+00:00'), (4, timestamptz '2026-11-01 06:30:00+00:00')"
    )
}

pub fn time_model(raw: &str) -> String {
    format!(
        "source times from {raw}.times (id int not null, at timestamptz not null check (at < timestamptz '2027-01-01 00:00:00+09:00')) grain id;
         model local grain id as
         select id, cast(at at time zone 'Asia/Tokyo' as date) as day, at at time zone 'America/New_York' as clock from times;
         model months grain id as
         select id, date_trunc('month', day) as month, date_trunc('week', day) as week, date_trunc('hour', clock) as hour,
           date_trunc('month', day) - interval '1 month' as before,
           clock at time zone 'UTC' as point from local;"
    )
}

/// Visits around the start of yesterday and of today in Tokyo
pub fn day_table(raw: &str) -> String {
    let today = "cast(cast(now() at time zone 'Asia/Tokyo' as date) as timestamp) at time zone 'Asia/Tokyo'";
    let rows: Vec<_> = [
        "- interval '86400.000001 seconds'",
        "- interval '86400 seconds'",
        "- interval '0.5 seconds'",
        "+ interval '0 seconds'",
    ]
    .iter()
    .enumerate()
    .map(|(i, x)| format!("select {} as id, {today} {x} as \"at\"", i + 1))
    .collect();
    format!("create table {raw}.visits as {}", rows.join(" union all "))
}

/// `extra` is one more condition of the query
pub fn day_model(raw: &str, extra: &str, contract: &str) -> String {
    format!(
        "source visits from {raw}.visits (id int not null, at timestamptz not null) grain id;
         model yesterday grain id
         {contract}
         as select id, at from visits
         where at >= start_of_day(today('Asia/Tokyo') - 1, 'Asia/Tokyo') and at < start_of_day(today('Asia/Tokyo'), 'Asia/Tokyo') {extra};"
    )
}

pub const YESTERDAY: &str = "all visits where cast(at at time zone 'Asia/Tokyo' as date) = today('Asia/Tokyo') - 1";

/// The rows with a wrong result
pub const TIME_DIFFERENCES: &str = "select id from local where not (
    (id = 1 and day = date '2026-01-01' and clock = timestamp '2026-01-01 09:59:59.999999')
    or (id = 2 and day = date '2026-01-02' and clock = timestamp '2026-01-01 10:00:00')
    or (id = 3 and day = date '2026-11-01' and clock = timestamp '2026-11-01 01:30:00')
    or (id = 4 and day = date '2026-11-01' and clock = timestamp '2026-11-01 01:30:00'))
    union all select id from months where not (
    (id = 1 and month = date '2026-01-01' and before = date '2025-12-01' and week = date '2025-12-29' and hour = timestamp '2026-01-01 09:00:00'
      and point = timestamptz '2026-01-01 09:59:59.999999+00:00')
    or (id = 2 and month = date '2026-01-01' and before = date '2025-12-01' and week = date '2025-12-29' and hour = timestamp '2026-01-01 10:00:00'
      and point = timestamptz '2026-01-01 10:00:00+00:00')
    or (id >= 3 and month = date '2026-11-01' and before = date '2026-10-01' and week = date '2026-10-26' and hour = timestamp '2026-11-01 01:00:00'
      and point = timestamptz '2026-11-01 01:30:00+00:00'))
    union all select count(*) from months having count(*) <> 4";
