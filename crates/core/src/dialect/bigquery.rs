use super::*;

pub struct BigQuery;

impl Dialect for BigQuery {
    fn set_op(&self, op: SetOp) -> &'static str {
        match op {
            SetOp::UnionAll => "union all",
            SetOp::Union => "union distinct",
            SetOp::Except => "except distinct",
            SetOp::Intersect => "intersect distinct",
        }
    }
    fn name(&self) -> &'static str {
        "bigquery"
    }
    fn verified(&self) -> bool {
        true
    }
    fn supports(&self, ty: Type) -> bool {
        !matches!(ty, Type::Timestamp | Type::TimestampTz)
    }
    /// References inside a view need the dataset name
    fn requires_schema(&self) -> bool {
        true
    }
    fn ident(&self, name: &str) -> String {
        // Table names are case-sensitive, so keep them as they are
        if needs_quote(name) { format!("`{name}`") } else { name.into() }
    }
    fn string(&self, s: &str) -> String {
        let s = s
            .replace('\\', "\\\\")
            .replace('\'', "\\'")
            .replace('\n', "\\n")
            .replace('\r', "\\r");
        format!("'{s}'")
    }
    /// `1.5` would be floating point
    fn decimal(&self, v: Dec) -> String {
        format!("numeric '{v}'")
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "int64",
            Type::Decimal => "numeric",
            Type::Text => "string",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    /// `numeric(38, 2)` is not allowed, and the values are already checked
    fn column_type(&self, ty: Type, _: Option<(u32, u32)>) -> String {
        if ty == Type::Bool { "bool" } else { self.cast_type(ty) }.into()
    }
    fn text_value(&self, s: &str) -> String {
        self.string(s)
    }
    fn values(&self, columns: &[(String, String)], rows: &[String], name: &str) -> String {
        let fields: Vec<_> = columns.iter().map(|(name, ty)| format!("{name} {ty}")).collect();
        // One value in parentheses would not be a struct
        let word = if columns.len() == 1 { "struct" } else { "" };
        let rows: Vec<_> = rows.iter().map(|r| format!("  {word}({r})")).collect();
        format!("unnest(array<struct<{}>>[\n{}\n]) as {name}", fields.join(", "), rows.join(",\n"))
    }
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("regexp_contains({x}, r'^({pattern})$')")
    }
    fn convert_text(&self, x: &str, to: Type) -> String {
        format!("safe_cast({x} as {})", self.cast_type(to))
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("float64")
    }
    /// The average of NUMERIC is a NUMERIC
    fn wide_average(&self) -> Option<&'static str> {
        Some("bignumeric")
    }
    fn finds_keys_in_expressions(&self) -> bool {
        false
    }
    fn places_nulls_in_aggregates(&self) -> bool {
        false
    }
    /// NUMERIC has at most 9 decimal places
    fn product_scale(&self) -> Option<u32> {
        Some(9)
    }
    fn max_scale(&self) -> u32 {
        9
    }
    fn type_test(&self, table: &[String], _: &str, c: &str, ty: Type, _: Option<(u32, u32)>) -> String {
        let like = match ty {
            Type::Int => "INT64",
            Type::Decimal => "NUMERIC%",
            Type::Text => "STRING%",
            Type::Date => "DATE",
            Type::Timestamp | Type::TimestampTz => unreachable!("not supported"),
            Type::Bool => "BOOL",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        let (name, dataset) = table.split_last().expect("at least one name");
        let dataset: String = dataset.iter().map(|p| self.ident(p) + ".").collect();
        format!(
            "select data_type as actual_type from {dataset}INFORMATION_SCHEMA.COLUMNS where table_name = {} and lower(column_name) = {} and data_type not like '{like}'",
            self.string(name),
            self.string(c.trim_matches('`'))
        )
    }
}
