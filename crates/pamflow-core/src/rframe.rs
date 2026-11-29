//! A small table with the data.table behaviour pamflow's table code relies on:
//! `merge(all.x = TRUE, sort = FALSE)` (key columns first, rows in the left
//! table's order), `setorder` (stable, NA first, text in C order), `rbindlist(fill =
//! TRUE)`, `unique(by = )`, `fread`-style typing and `fwrite`-style output.

use crate::rcsv::{quote_auto, Table, EOL};
use crate::rnum::fwrite_num;
use chrono::TimeZone;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;

/// One cell.
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Na,
    S(String),
    N(f64),
    B(bool),
    /// A time: seconds since 1970 (UTC), shown in a time zone when written.
    T(f64),
    /// A date: days since 1970.
    D(i64),
}

impl V {
    pub fn num(&self) -> Option<f64> {
        match self {
            V::N(x) | V::T(x) => Some(*x),
            V::D(d) => Some(*d as f64),
            V::B(b) => Some(f64::from(*b)),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            V::S(s) => Some(s),
            _ => None,
        }
    }
    pub fn is_na(&self) -> bool {
        matches!(self, V::Na)
    }
    /// A string identifying the value, for joins and `unique`.
    fn key(&self) -> String {
        match self {
            V::Na => "\u{0}NA".into(),
            V::S(s) => format!("s{s}"),
            V::N(x) => format!("n{}", x.to_bits()),
            V::B(b) => format!("b{b}"),
            V::T(x) => format!("t{}", x.to_bits()),
            V::D(d) => format!("d{d}"),
        }
    }
}

/// How times are written.
#[derive(Clone, Copy)]
pub enum TimeFormat {
    /// `%Y-%m-%d %H:%M:%OS1` (fractional seconds truncated to a tenth).
    Tenths,
    /// `%Y-%m-%d %H:%M:%S`.
    Seconds,
}

/// A time in `tz`, written like R's `format()` (fractions of a second truncated).
pub fn format_time(secs: f64, tz: &chrono_tz::Tz, fmt: TimeFormat) -> String {
    let base = secs.floor();
    let local = tz.timestamp_opt(base as i64, 0).single();
    let Some(local) = local else { return String::new() };
    let mut s = local.format("%Y-%m-%d %H:%M:%S").to_string();
    if let TimeFormat::Tenths = fmt {
        let digit = (((secs - base) * 10.0).floor() as i64).clamp(0, 9);
        s.push_str(&format!(".{digit}"));
    }
    s
}

/// The local date of a time, as days since 1970.
pub fn local_date(secs: f64, tz: &chrono_tz::Tz) -> Option<i64> {
    let local = tz.timestamp_opt(secs.floor() as i64, 0).single()?;
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?;
    Some((local.date_naive() - epoch).num_days())
}

pub fn days_to_string(d: i64) -> String {
    chrono::NaiveDate::from_ymd_opt(1970, 1, 1)
        .and_then(|e| e.checked_add_signed(chrono::Duration::days(d)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<V>>,
}

impl Frame {
    pub fn new(cols: &[&str]) -> Frame {
        Frame { cols: cols.iter().map(|c| c.to_string()).collect(), rows: Vec::new() }
    }

    pub fn nrow(&self) -> usize {
        self.rows.len()
    }

    pub fn idx(&self, name: &str) -> Option<usize> {
        self.cols.iter().position(|c| c == name)
    }

    /// The column's values (panics if it does not exist: a programming error).
    pub fn col(&self, name: &str) -> Vec<V> {
        let i = self.idx(name).unwrap_or_else(|| panic!("no column {name}"));
        self.rows.iter().map(|r| r[i].clone()).collect()
    }

    /// Add a column, or replace it when it exists.
    pub fn set(&mut self, name: &str, values: Vec<V>) {
        match self.idx(name) {
            Some(i) => self.rows.iter_mut().zip(values).for_each(|(r, v)| r[i] = v),
            None => {
                self.cols.push(name.to_string());
                self.rows.iter_mut().zip(values).for_each(|(r, v)| r.push(v));
            }
        }
    }

    pub fn drop_cols(&mut self, names: &[&str]) {
        let keep: Vec<usize> = (0..self.cols.len()).filter(|i| !names.contains(&self.cols[*i].as_str())).collect();
        self.cols = keep.iter().map(|&i| self.cols[i].clone()).collect();
        for r in self.rows.iter_mut() {
            *r = keep.iter().map(|&i| r[i].clone()).collect();
        }
    }

    /// `setnames`
    pub fn rename(&mut self, from: &str, to: &str) {
        if let Some(i) = self.idx(from) {
            self.cols[i] = to.to_string();
        }
    }

    /// `setcolorder(x, first)`: the named columns first, in that order (those that
    /// exist), then the rest as they were.
    pub fn set_order(&mut self, first: &[&str]) {
        let mut order: Vec<usize> = first.iter().filter_map(|n| self.idx(n)).collect();
        let rest: Vec<usize> = (0..self.cols.len()).filter(|i| !order.contains(i)).collect();
        order.extend(rest);
        self.cols = order.iter().map(|&i| self.cols[i].clone()).collect();
        for r in self.rows.iter_mut() {
            *r = order.iter().map(|&i| r[i].clone()).collect();
        }
    }

    pub fn filter(&self, keep: &[bool]) -> Frame {
        Frame {
            cols: self.cols.clone(),
            rows: self.rows.iter().zip(keep).filter(|(_, k)| **k).map(|(r, _)| r.clone()).collect(),
        }
    }

    /// `unique(x, by = )`: the first row of each key.
    pub fn unique_by(&self, by: &[&str]) -> Frame {
        let idx: Vec<usize> = by.iter().map(|b| self.idx(b).unwrap_or_else(|| panic!("no column {b}"))).collect();
        let mut seen = std::collections::HashSet::new();
        let keep: Vec<bool> = self.rows.iter().map(|r| seen.insert(idx.iter().map(|&i| r[i].key()).collect::<Vec<_>>().join("\u{1}"))).collect();
        self.filter(&keep)
    }

    /// `merge(x, y, by, all.x = TRUE, sort = FALSE)`.
    pub fn merge_left(&self, y: &Frame, by: &[&str]) -> Frame {
        let xi: Vec<usize> = by.iter().map(|b| self.idx(b).unwrap_or_else(|| panic!("no column {b}"))).collect();
        let yi: Vec<usize> = by.iter().map(|b| y.idx(b).unwrap_or_else(|| panic!("no column {b}"))).collect();
        let x_rest: Vec<usize> = (0..self.cols.len()).filter(|i| !xi.contains(i)).collect();
        let y_rest: Vec<usize> = (0..y.cols.len()).filter(|i| !yi.contains(i)).collect();
        let mut lookup: HashMap<String, Vec<usize>> = HashMap::new();
        for (n, r) in y.rows.iter().enumerate() {
            lookup.entry(yi.iter().map(|&i| r[i].key()).collect::<Vec<_>>().join("\u{1}")).or_default().push(n);
        }
        // a column name in both gets .x / .y, as merge() does
        let clash = |name: &str, other: &Frame, own_rest: &[usize], rest_of_other: &[usize]| {
            own_rest.iter().any(|&i| self.cols[i] == name) && rest_of_other.iter().any(|&i| other.cols[i] == name)
        };
        let mut cols: Vec<String> = by.iter().map(|b| b.to_string()).collect();
        for &i in &x_rest {
            let n = &self.cols[i];
            cols.push(if clash(n, y, &x_rest, &y_rest) { format!("{n}.x") } else { n.clone() });
        }
        for &i in &y_rest {
            let n = &y.cols[i];
            cols.push(if x_rest.iter().any(|&j| &self.cols[j] == n) { format!("{n}.y") } else { n.clone() });
        }
        let mut rows = Vec::new();
        for r in &self.rows {
            let key = xi.iter().map(|&i| r[i].key()).collect::<Vec<_>>().join("\u{1}");
            let matches = lookup.get(&key);
            let mut base: Vec<V> = xi.iter().map(|&i| r[i].clone()).collect();
            base.extend(x_rest.iter().map(|&i| r[i].clone()));
            match matches {
                Some(ms) => {
                    for &m in ms {
                        let mut row = base.clone();
                        row.extend(y_rest.iter().map(|&i| y.rows[m][i].clone()));
                        rows.push(row);
                    }
                }
                None => {
                    let mut row = base;
                    row.extend(y_rest.iter().map(|_| V::Na));
                    rows.push(row);
                }
            }
        }
        Frame { cols, rows }
    }

    /// `setorder(x, by)`: stable, NA first, text in C order.
    pub fn set_order_by(&mut self, by: &[&str]) {
        let idx: Vec<usize> = by.iter().map(|b| self.idx(b).unwrap_or_else(|| panic!("no column {b}"))).collect();
        self.rows.sort_by(|a, b| {
            for &i in &idx {
                let o = cmp_v(&a[i], &b[i]);
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
    }

    /// `rbindlist(fill = TRUE)`: columns in order of first appearance.
    pub fn rbind_fill(frames: Vec<Frame>) -> Frame {
        let mut cols: Vec<String> = Vec::new();
        for f in &frames {
            for c in &f.cols {
                if !cols.contains(c) {
                    cols.push(c.clone());
                }
            }
        }
        let mut rows = Vec::new();
        for f in &frames {
            let map: Vec<Option<usize>> = cols.iter().map(|c| f.idx(c)).collect();
            for r in &f.rows {
                rows.push(map.iter().map(|m| m.map(|i| r[i].clone()).unwrap_or(V::Na)).collect());
            }
        }
        Frame { cols, rows }
    }

    /// `fread`: each column typed as numbers, logicals or text.
    pub fn read_csv(path: &Path) -> Option<Frame> {
        let t = Table::read(path)?;
        let ncol = t.names.len();
        let mut types = Vec::with_capacity(ncol);
        for c in 0..ncol {
            let present: Vec<&str> = t.rows.iter().map(|r| r[c].as_str()).filter(|v| !v.is_empty() && *v != "NA").collect();
            let ty = if present.is_empty() {
                'n'
            } else if present.iter().all(|v| matches!(*v, "TRUE" | "FALSE" | "true" | "false" | "True" | "False")) {
                'b'
            } else if present.iter().all(|v| v.parse::<f64>().is_ok()) {
                'd'
            } else {
                's'
            };
            types.push(ty);
        }
        let rows = t
            .rows
            .iter()
            .map(|r| {
                (0..ncol)
                    .map(|c| {
                        let v = r[c].as_str();
                        match types[c] {
                            'n' => V::Na,
                            _ if v == "NA" => V::Na,
                            'b' if v.is_empty() => V::Na,
                            'b' => V::B(v.eq_ignore_ascii_case("true")),
                            'd' if v.is_empty() => V::Na,
                            'd' => V::N(v.parse().unwrap_or(f64::NAN)),
                            _ => V::S(v.to_string()),
                        }
                    })
                    .collect()
            })
            .collect();
        Some(Frame { cols: t.names, rows })
    }

    /// `fwrite`. A table with no columns gives an empty file and a warning (returned).
    pub fn write_csv(&self, path: &Path, tz: &chrono_tz::Tz, fmt: TimeFormat) -> std::io::Result<Option<String>> {
        if self.cols.is_empty() {
            std::fs::write(path, "")?;
            return Ok(Some(format!(
                "Input has no columns; creating an empty file at '{}' and exiting.",
                path.to_string_lossy().replace('/', "\\")
            )));
        }
        let mut out = String::new();
        out.push_str(&self.cols.iter().map(|c| quote_auto(c)).collect::<Vec<_>>().join(","));
        out.push_str(EOL);
        for r in &self.rows {
            let cells: Vec<String> = r
                .iter()
                .map(|v| match v {
                    V::Na => String::new(),
                    V::S(s) if s.is_empty() => "\"\"".into(),
                    V::S(s) => quote_auto(s),
                    V::N(x) => fwrite_num(*x),
                    V::B(b) => if *b { "TRUE" } else { "FALSE" }.into(),
                    V::T(x) => format_time(*x, tz, fmt),
                    V::D(d) => days_to_string(*d),
                })
                .collect();
            out.push_str(&cells.join(","));
            out.push_str(EOL);
        }
        std::fs::write(path, out)?;
        Ok(None)
    }
}

/// Order of two cells for `setorder`: NA first; text bytewise (C locale); numbers by value.
pub fn cmp_v(a: &V, b: &V) -> Ordering {
    match (a, b) {
        (V::Na, V::Na) => Ordering::Equal,
        (V::Na, _) => Ordering::Less,
        (_, V::Na) => Ordering::Greater,
        (V::S(x), V::S(y)) => x.as_bytes().cmp(y.as_bytes()),
        (x, y) => match (x.num(), y.num()) {
            (Some(p), Some(q)) => p.partial_cmp(&q).unwrap_or(Ordering::Equal),
            _ => Ordering::Equal,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> V {
        V::S(x.into())
    }

    #[test]
    fn merge_puts_the_key_first_and_keeps_the_left_order() {
        let a = Frame { cols: vec!["rel".into(), "v".into(), "g".into()], rows: vec![vec![s("x"), V::N(1.0), s("A")], vec![s("y"), V::N(2.0), s("B")]] };
        let b = Frame { cols: vec!["rel".into(), "w".into()], rows: vec![vec![s("y"), V::N(3.0)], vec![s("z"), V::N(4.0)]] };
        let m = a.merge_left(&b, &["rel"]);
        assert_eq!(m.cols, ["rel", "v", "g", "w"]);
        assert_eq!(m.rows[0], vec![s("x"), V::N(1.0), s("A"), V::Na]);
        assert_eq!(m.rows[1], vec![s("y"), V::N(2.0), s("B"), V::N(3.0)]);
    }

    #[test]
    fn order_is_stable_with_na_first_and_c_order_text() {
        let mut f = Frame { cols: vec!["g".into(), "t".into()], rows: vec![
            vec![s("b"), V::N(3.0)], vec![V::Na, V::N(2.0)], vec![s("a"), V::N(1.0)], vec![s("B"), V::N(5.0)], vec![s("a"), V::N(0.0)]] };
        f.set_order_by(&["g", "t"]);
        let g: Vec<String> = f.rows.iter().map(|r| r[0].text().unwrap_or("NA").to_string()).collect();
        assert_eq!(g, ["NA", "B", "a", "a", "b"]);
        assert_eq!(f.rows[2][1], V::N(0.0));
    }

    #[test]
    fn times_are_truncated_like_r() {
        let tz: chrono_tz::Tz = "Asia/Kolkata".parse().unwrap();
        let t0 = 1775394000.0; // 2026-04-05 18:30:00 local
        let show = |d: f64| format_time(t0 + d, &tz, TimeFormat::Tenths);
        // R: 0.1 -> .0, 0.3 -> .2, 0.6 -> .5, 0.5 -> .5, 3.3 -> .2 (the stored double is a little below)
        assert_eq!(show(0.1), "2026-04-05 18:30:00.0");
        assert_eq!(show(0.3), "2026-04-05 18:30:00.2");
        assert_eq!(show(0.6), "2026-04-05 18:30:00.5");
        assert_eq!(show(1.5), "2026-04-05 18:30:01.5");
        assert_eq!(show(3.3), "2026-04-05 18:30:03.2");
        assert_eq!(show(9.9), "2026-04-05 18:30:09.9");
    }
}
