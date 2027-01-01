use super::*;

pub struct Snowflake;

impl Dialect for Snowflake {
    fn name(&self) -> &'static str {
        "snowflake"
    }
    fn string_agg(&self, x: &str, separator: &str, order: &str) -> String {
        format!("listagg({x}, {separator}) within group (order by {order})")
    }
    fn has_qualify(&self) -> bool {
        true
    }
    fn verified(&self) -> bool {
        false
    }
    fn supports(&self, ty: Type) -> bool {
        !matches!(ty, Type::Timestamp | Type::TimestampTz)
    }
    fn default_schema(&self) -> Option<&'static str> {
        Some("public")
    }
    /// Unquoted names become upper case, so quoted names use upper case too
    fn ident(&self, name: &str) -> String {
        if needs_quote(name) {
            format!("\"{}\"", name.to_ascii_uppercase())
        } else {
            name.into()
        }
    }
    fn string(&self, s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
    }
    fn cast_type(&self, ty: Type) -> &'static str {
        match ty {
            Type::Int => "number(38, 0)",
            Type::Decimal => "number(38, 9)",
            Type::Text => "varchar",
            Type::Date => "date",
            _ => unreachable!("checked when resolving"),
        }
    }
    /// Always compares the whole text
    fn matches(&self, x: &str, pattern: &str) -> String {
        format!("regexp_like({x}, '{pattern}')")
    }
    /// The date formats that a plain cast accepts depend on the session
    fn convert_text(&self, x: &str, to: Type) -> String {
        if to == Type::Date {
            format!("try_to_date({x}, 'YYYY-MM-DD')")
        } else {
            format!("try_cast({x} as {})", self.cast_type(to))
        }
    }
    fn date_text(&self, x: &str) -> String {
        format!("to_varchar({x}, 'YYYY-MM-DD')")
    }
    fn float_type(&self) -> Option<&'static str> {
        Some("double")
    }
    fn bool_min_max(&self) -> Option<(&'static str, &'static str)> {
        Some(("booland_agg", "boolor_agg"))
    }
    /// A product has the sum of both scales or 12 decimal places, whichever is smaller (or the larger scale, if one is over 12)
    fn product_scale(&self) -> Option<u32> {
        Some(12)
    }
    fn type_test(&self, _: &[String], from: &str, c: &str, ty: Type, _: Option<(u32, u32)>) -> String {
        let like = match ty {
            Type::Int => "NUMBER(%,0)%",
            Type::Decimal => "NUMBER(%",
            Type::Text => "VARCHAR%",
            Type::Date => "DATE%",
            Type::Timestamp | Type::TimestampTz => unreachable!("not supported"),
            Type::Bool => "BOOLEAN%",
            Type::Float => unreachable!("a source cannot declare a float"),
        };
        format!(
            "select system$typeof({c}) as actual_type from {from} where {c} is not null and system$typeof({c}) not like '{like}' limit 1"
        )
    }
}
