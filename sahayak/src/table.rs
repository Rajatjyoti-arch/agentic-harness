//! Questions about a CSV file, answered by code. Asked to add up a column, small models write an
//! `awk` line that is wrong as often as not, and its result looks like any other number.

use crate::text::one_line;
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;

struct Table {
    head: Vec<String>,
    rows: Vec<Vec<String>>,
}

/// `args` are those of the tool: do, column, where, by.
pub fn ask(text: &str, args: &Value) -> Result<String, String> {
    let given = |k: &str| args[k].as_str().map(str::trim).filter(|v| !v.is_empty());
    let mut t = Table::parse(text)?;
    let all = t.rows.len();
    if let Some(w) = given("where") {
        t.keep(w)?;
        if t.rows.is_empty() {
            return Ok(format!("None of the {all} rows fits: {w}"));
        }
    }
    let kept = if t.rows.len() < all { format!(", out of {all}") } else { String::new() };
    let what = given("do").unwrap_or("look");
    let columns = given("column").map(|c| t.columns(c)).transpose()?;
    if what == "look" {
        return Ok(format!("{} rows{kept}. The first ones:\n{}", t.rows.len(), t.show(&t.rows[..t.rows.len().min(5)])));
    }
    if what == "list" {
        if let Some(c) = &columns {
            t.rows.sort_by(|a, b| value(b, c).partial_cmp(&value(a, c)).unwrap_or(Ordering::Equal));
        }
        return Ok(format!("{}\n[{} rows{kept}]", t.show(&t.rows), t.rows.len()));
    }
    if what != "count" && columns.is_none() {
        return Err(format!("{what} needs a \"column\". The columns are: {}", t.head.join(", ")));
    }
    let (name, columns) = (given("column").unwrap_or("rows"), columns.unwrap_or_default());
    let mut groups: BTreeMap<String, Vec<&Vec<String>>> = BTreeMap::new();
    let by = given("by").map(|b| t.columns(b)).transpose()?.unwrap_or_default();
    for r in &t.rows {
        groups.entry(by.iter().map(|c| cell(r, *c)).collect::<Vec<_>>().join(", ")).or_default().push(r);
    }
    let results = groups.iter().map(|(key, rows)| t.sum_up(what, name, &columns, rows).map(|(v, s)| (v, key, s)));
    let mut results = results.collect::<Result<Vec<_>, _>>()?;
    if by.is_empty() {
        return Ok(results.remove(0).2 + &kept);
    }
    results.sort_by(|a, b| b.0.total_cmp(&a.0));
    let lines: Vec<String> = results.iter().map(|(_, key, s)| format!("{key}: {s}")).collect();
    Ok(format!("{}\n[{} groups{kept}]", lines.join("\n"), lines.len()))
}

/// What a request names that a question about the table leaves out: "Pune" where all cities were added up.
pub fn overlooked(text: &str, args: &Value, request: &str) -> Option<String> {
    let given = |k: &str| args[k].as_str().unwrap_or("");
    if !["sum", "average", "count", "min", "max"].contains(&given("do")) {
        return None;
    }
    let words = |s: &str| format!(" {} ", s.to_lowercase().split(|c: char| !c.is_alphanumeric()).collect::<Vec<_>>().join(" "));
    let (asked, filter) = (words(request), words(given("where")));
    let mut t = Table::parse(text).ok()?;
    if !filter.trim().is_empty() {
        t.keep(given("where")).ok()?;
    }
    let by = t.columns(given("by")).unwrap_or_default();
    let missing = |c: usize| {
        let named = |r: &&Vec<String>| {
            let v = cell(r, c);
            v.chars().count() > 2 && number(v).is_none() && asked.contains(&words(v)) && !filter.contains(&words(v))
        };
        let rows: Vec<&Vec<String>> = t.rows.iter().filter(named).collect();
        let what = rows.first().map(|r| cell(r, c))?;
        (rows.len() < t.rows.len()).then(|| format!("the request names \"{what}\", a {}, and {OVERLOOKED}", t.head[c]))
    };
    (0..t.head.len()).filter(|c| !by.contains(c)).find_map(missing)
}

pub const OVERLOOKED: &str = "this is about other rows too";

fn cell(row: &[String], column: usize) -> &str {
    row.get(column).map_or("", |c| c.trim())
}

/// The number in a row, or the product if there are several columns.
fn value(row: &[String], columns: &[usize]) -> Option<f64> {
    columns.iter().map(|c| number(cell(row, *c))).product()
}

/// "1,234.50", "1.234,50", "₹1,23,456" and "48%" are numbers. "12 kg" and "2026-01-05" are not.
fn number(s: &str) -> Option<f64> {
    let s = s.trim_start_matches("Rs").trim_matches(|c: char| c.is_whitespace() || "₹$€£%".contains(c));
    if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c)) {
        return None;
    }
    let comma_is_decimal = match (s.rfind(','), s.rfind('.')) {
        (Some(c), Some(d)) => c > d,
        // "1,234" is a thousand, but "12,5" is twelve and a half.
        (Some(c), None) => s.len() - c != 4,
        _ => false,
    };
    let s = if comma_is_decimal { s.replace('.', "").replace(',', ".") } else { s.replace(',', "") };
    s.parse().ok()
}

fn plain(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl Table {
    fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}');
        let first = text.lines().next().unwrap_or("");
        let separator = ['|', '\t', ';', ','].into_iter().max_by_key(|s| first.matches(*s).count()).unwrap_or(',');
        let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
        let mut chars = text.chars().chain(['\n']).peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' if quoted && chars.peek() == Some(&'"') => cell.extend(chars.next()),
                '"' if quoted || cell.trim().is_empty() => quoted = !quoted,
                '\n' if !quoted => {
                    row.push(std::mem::take(&mut cell));
                    rows.push(std::mem::take(&mut row));
                }
                c if c == separator && !quoted => row.push(std::mem::take(&mut cell)),
                c => cell.push(c),
            }
        }
        if quoted {
            return Err("a quotation mark in this file is never closed, so its rows can't be told apart".into());
        }
        rows.retain(|r: &Vec<String>| r.iter().any(|c| !c.trim().is_empty()));
        if rows.is_empty() {
            return Err("this table is empty".into());
        }
        // Without names for the columns, their numbers have to do. A year may be a name.
        let data = |c: &String| number(c.trim()).is_some_and(|v| v.fract() != 0.0 || !(1900.0..=2100.0).contains(&v));
        let head = if rows[0].iter().any(data) {
            (1..=rows[0].len()).map(|n| n.to_string()).collect()
        } else {
            rows.remove(0).iter().map(|c| c.trim().to_string()).collect()
        };
        Ok(Self { head, rows })
    }

    /// "price" or "price*quantity".
    fn columns(&self, names: &str) -> Result<Vec<usize>, String> {
        names.split('*').map(|n| self.column(n)).collect()
    }

    fn column(&self, name: &str) -> Result<usize, String> {
        let want = name.trim_matches(|c: char| c.is_whitespace() || "\"'`".contains(c)).to_lowercase();
        let head: Vec<String> = self.head.iter().map(|h| h.to_lowercase()).collect();
        let mut part = (0..head.len()).filter(|i| !want.is_empty() && head[*i].contains(&want));
        head.iter()
            .position(|h| *h == want)
            .or_else(|| part.next().filter(|_| part.next().is_none()))
            .ok_or_else(|| format!("there is no column \"{want}\". The columns are: {}", self.head.join(", ")))
    }

    /// Keeps the rows that fit "city=Pune and price>100".
    fn keep(&mut self, conditions: &str) -> Result<(), String> {
        const SIGNS: [&str; 9] = [">=", "<=", "!=", "==", " contains ", " is ", "=", ">", "<"];
        for c in conditions.split(" and ").flat_map(|c| c.split(" AND ")) {
            let found = SIGNS.iter().filter_map(|s| Some((c.find(s)?, *s))).min_by_key(|(i, s)| (*i, usize::MAX - s.len()));
            let (at, sign) = found.ok_or_else(|| format!("can't read \"{c}\". Write it like: city=Pune and price>100"))?;
            let column = self.column(&c[..at])?;
            let want = c[at + sign.len()..].trim_matches(|c: char| c.is_whitespace() || "\"'".contains(c)).to_lowercase();
            self.rows.retain(|r| {
                let have = cell(r, column).to_lowercase();
                let order = match (number(&have), number(&want)) {
                    (Some(a), Some(b)) => a.partial_cmp(&b),
                    // "n/a" is neither more nor less than 100.
                    (None, Some(_)) if sign.starts_with(['<', '>']) => None,
                    _ => Some(have.cmp(&want)),
                };
                order.is_some_and(|o| match sign {
                    ">=" => o.is_ge(),
                    "<=" => o.is_le(),
                    ">" => o.is_gt(),
                    "<" => o.is_lt(),
                    "!=" => o.is_ne(),
                    " contains " => have.contains(&want),
                    _ => o.is_eq(),
                })
            });
        }
        Ok(())
    }

    /// One result over some rows, as a number and in words.
    fn sum_up(&self, what: &str, name: &str, columns: &[usize], rows: &[&Vec<String>]) -> Result<(f64, String), String> {
        let n = rows.len();
        if what == "count" {
            // "The total number of units" is not how many rows there are.
            let sum = (!columns.is_empty()).then(|| self.sum_up("sum", name, columns, rows).ok()).flatten();
            return Ok((n as f64, format!("{n} rows{}", sum.map_or(String::new(), |(_, s)| format!("; {s}")))));
        }
        let mut found: Vec<(f64, &Vec<String>)> = rows.iter().filter_map(|r| Some((value(r, columns)?, *r))).collect();
        if found.is_empty() {
            return Err(format!("{name} holds no numbers, such as in: {}", self.show(&self.rows[..1])));
        }
        let sum: f64 = found.iter().map(|(v, _)| v).sum();
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (v, more) = match what {
            "sum" => (sum, String::new()),
            "average" => (sum / found.len() as f64, String::new()),
            "min" => (found[0].0, format!(" in: {}", self.pairs(found[0].1))),
            "max" => (found[found.len() - 1].0, format!(" in: {}", self.pairs(found[found.len() - 1].1))),
            _ => {
                return Err(format!(
                    "can't {what}. This only reads: choose look, sum, average, count, min, max or list. To change a file, use edit or write"
                ));
            }
        };
        let left = if found.len() < n { format!(", {} rows without a number left out", n - found.len()) } else { String::new() };
        Ok((v, format!("{what} of {name} = {}{more} ({} rows{left})", plain(v), found.len())))
    }

    fn pairs(&self, row: &[String]) -> String {
        self.head.iter().enumerate().map(|(i, h)| format!("{h}={}", cell(row, i))).collect::<Vec<_>>().join(", ")
    }

    fn show(&self, rows: &[Vec<String>]) -> String {
        let line = |r: &Vec<String>| r.iter().map(|c| one_line(c, 80)).collect::<Vec<_>>().join(" | ");
        std::iter::once(line(&self.head)).chain(rows.iter().map(line)).collect::<Vec<_>>().join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ORDERS: &str = "\u{feff}Order,City,Quantity,Price\r\n1,Pune,2,\"1,200.50\"\r\n2,Delhi,1,₹300\r\n3,\"Pune\",3,100\r\n4,\"Navi \"\"New\"\" Mumbai, IN\",1,n/a\r\n";

    fn get(args: Value) -> String {
        ask(ORDERS, &args).unwrap_or_else(|e| format!("ERROR {e}"))
    }

    #[test]
    fn answers_questions_about_a_table() {
        assert_eq!(
            get(json!({"do": "sum", "column": "price"})),
            "sum of price = 1600.5 (3 rows, 1 rows without a number left out)"
        );
        assert_eq!(
            get(json!({"do": "sum", "column": "quantity*price", "where": "city = Pune"})),
            "sum of quantity*price = 2701 (2 rows), out of 4"
        );
        assert_eq!(
            get(json!({"do": "average", "column": "qua", "where": "price>=100 and city!=\"Delhi\""})),
            "average of qua = 2.5 (2 rows), out of 4"
        );
        assert_eq!(
            get(json!({"do": "count", "by": "city"})),
            "Pune: 2 rows\nDelhi: 1 rows\nNavi \"New\" Mumbai, IN: 1 rows\n[3 groups]"
        );
        assert_eq!(get(json!({"do": "count", "column": "quantity"})), "4 rows; sum of quantity = 7 (4 rows)");
        assert_eq!(get(json!({"do": "count", "column": "city"})), "4 rows");
        assert!(get(json!({"do": "max", "column": "Price"})).starts_with("max of Price = 1200.5 in: Order=1, City=Pune"));
        assert!(get(json!({"do": "list", "column": "quantity"})).starts_with("Order | City | Quantity | Price\n3 | Pune"));
        assert!(get(json!({})).starts_with("4 rows. The first ones:\nOrder | City"));
        assert_eq!(get(json!({"do": "count", "where": "city contains goa"})), "None of the 4 rows fits: city contains goa");
    }

    #[test]
    fn notices_what_a_question_leaves_out() {
        let miss = |args: Value, request: &str| overlooked(ORDERS, &args, request);
        let all = json!({"do": "sum", "column": "price"});
        let said = miss(all.clone(), "How much do the orders from Pune cost? See orders.csv").unwrap();
        assert!(said.starts_with("the request names \"Pune\", a City"), "{said}");
        assert!(miss(all.clone(), "everything but PUNE, please").is_some());
        assert!(miss(json!({"do": "sum", "column": "price", "where": "price>50"}), "orders over 50 from Pune").is_some());
        for (args, request) in [
            (all.clone(), "How much do all orders cost?"),
            (all.clone(), "What is the price of 100 punes?"),
            (json!({"do": "sum", "column": "price", "where": "city=Pune"}), "orders from Pune"),
            (json!({"do": "sum", "column": "price", "by": "city"}), "Is Pune more than Delhi?"),
            (json!({"do": "look"}), "orders from Pune"),
        ] {
            assert_eq!(miss(args, request), None, "{request}");
        }
        let one = overlooked("city,price\nPune,1\nPune,2\n", &all, "orders from Pune");
        assert_eq!(one, None, "these are all rows");
    }

    #[test]
    fn says_what_is_wrong_instead_of_giving_a_wrong_number() {
        for (args, want) in [
            (json!({"do": "sum", "column": "amount"}), "The columns are: Order, City, Quantity, Price"),
            (json!({"do": "sum", "column": "city"}), "holds no numbers"),
            (json!({"do": "sum"}), "needs a \"column\""),
            (json!({"do": "guess", "column": "price"}), "can't guess"),
            (json!({"do": "sum", "column": "price", "where": "expensive"}), "can't read"),
        ] {
            let said = get(args);
            assert!(said.contains(want), "{said}");
        }
        assert!(ask("a,b\n1,\"x\n2,y\n", &json!({})).unwrap_err().contains("never closed"));
        assert!(ask("\n\n", &json!({})).is_err());
    }

    #[test]
    fn reads_numbers_the_way_people_write_them() {
        for (s, want) in [
            ("1,234", 1234.0),
            ("1,23,456", 123_456.0),
            ("12,5", 12.5),
            ("1.234,50", 1234.5),
            ("-3", -3.0),
            ("48%", 48.0),
            ("Rs 250", 250.0),
            ("$ 9.99", 9.99),
        ] {
            assert_eq!(number(s), Some(want), "{s}");
        }
        for s in ["", "n/a", "12 kg", "2026-01-05", "-", "nan", "inf"] {
            assert_eq!(number(s), None, "{s}");
        }
        let years = ask("Region,2024,2025\nNorth,10,20\nSouth,1,2\n", &json!({"do": "sum", "column": "2025"}));
        assert_eq!(years.unwrap(), "sum of 2025 = 22 (2 rows)");
        assert_eq!(ask("Jan;120\nFeb;95,5\n", &json!({"do": "sum", "column": "2"})).unwrap(), "sum of 2 = 215.5 (2 rows)");
    }
}
