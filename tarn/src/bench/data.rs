//! Rows for `{{ data.COLUMN }}`: a CSV or JSON file from which each
//! request of a benchmark takes one row.

use crate::error::TarnError;
use crate::faker::with_rng;
use crate::model::{BenchData, DataOrder, Step, TestFile};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// One row: column name to value. CSV values are strings, JSON values
/// keep their type.
pub type Row = serde_json::Map<String, Value>;

/// The rows of a data file; never empty.
#[derive(Debug, Clone, PartialEq)]
pub struct DataSet {
    rows: Vec<Row>,
    order: DataOrder,
}

impl DataSet {
    /// Read `data.file`, relative to `base_dir`.
    pub fn load(data: &BenchData, base_dir: &Path) -> Result<Self, TarnError> {
        let path = base_dir.join(&data.file);
        let fail = |problem: String| {
            TarnError::Config(format!("bench data file {}: {problem}", path.display()))
        };
        let text = std::fs::read_to_string(&path).map_err(|e| fail(e.to_string()))?;
        let text = text.trim_start_matches('\u{feff}');
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        let rows = match extension.as_deref() {
            Some("csv") => csv_rows(text),
            Some("json") => json_rows(text),
            _ => Err("must end in .csv or .json".into()),
        }
        .map_err(fail)?;
        if rows.is_empty() {
            return Err(fail("has no rows".into()));
        }
        Ok(Self {
            rows,
            order: data.order,
        })
    }

    pub fn first(&self) -> &Row {
        &self.rows[0]
    }

    /// The first row with only the columns every row has: a template
    /// that resolves against it resolves against each row.
    pub fn common_row(&self) -> Row {
        let mut row = self.rows[0].clone();
        row.retain(|column, _| self.rows.iter().all(|row| row.contains_key(column)));
        row
    }
}

fn csv_rows(text: &str) -> Result<Vec<Row>, String> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let headers = reader.headers().map_err(|e| e.to_string())?.clone();
    let mut seen = HashSet::new();
    for header in &headers {
        if header.trim().is_empty() {
            return Err("has a column without a name in its header row".into());
        }
        if !seen.insert(header.trim()) {
            return Err(format!("has the column '{}' twice", header.trim()));
        }
    }
    reader
        .records()
        .map(|record| {
            let record = record.map_err(|e| e.to_string())?;
            Ok(headers
                .iter()
                .zip(&record)
                .map(|(column, value)| (column.trim().to_string(), Value::from(value)))
                .collect())
        })
        .collect()
}

fn json_rows(text: &str) -> Result<Vec<Row>, String> {
    let expected = "must be a list of objects, such as [{\"id\": 1}]";
    let Value::Array(items) = serde_json::from_str(text).map_err(|e| e.to_string())? else {
        return Err(expected.into());
    };
    items
        .into_iter()
        .map(|item| match item {
            Value::Object(row) => Ok(row),
            _ => Err(expected.to_string()),
        })
        .collect()
}

/// The data source of a step: its own, else the one in `defaults:`.
fn source<'a>(step: &'a Step, test_file: &'a TestFile) -> Option<&'a BenchData> {
    let of_defaults = || test_file.defaults.as_ref()?.bench.as_ref()?.data.as_ref();
    step.bench
        .as_ref()
        .and_then(|bench| bench.data.as_ref())
        .or_else(of_defaults)
}

/// The row a step uses outside a benchmark; empty without a data file.
pub fn first_row(step: &Step, test_file: &TestFile, base_dir: &Path) -> Result<Row, TarnError> {
    match source(step, test_file) {
        Some(data) => Ok(DataSet::load(data, base_dir)?.first().clone()),
        None => Ok(Row::new()),
    }
}

/// Hands out the rows of a [`DataSet`] in its order, without end.
#[derive(Debug)]
pub struct Rows {
    set: DataSet,
    next: usize,
    rng: StdRng,
}

impl Rows {
    /// The random order follows the faker seed, when one is set.
    pub fn new(set: DataSet) -> Self {
        Self {
            set,
            next: 0,
            rng: StdRng::seed_from_u64(with_rng(|rng| rng.next_u64())),
        }
    }

    pub fn set(&self) -> &DataSet {
        &self.set
    }

    pub fn take(&mut self) -> Row {
        let index = match self.set.order {
            DataOrder::Sequential => {
                let index = self.next;
                self.next = (index + 1) % self.set.rows.len();
                index
            }
            DataOrder::Random => self.rng.random_range(0..self.set.rows.len()),
        };
        self.set.rows[index].clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::faker::reset_for_test;
    use serde_json::json;

    fn load(name: &str, content: &str, order: DataOrder) -> Result<DataSet, String> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), content).unwrap();
        let data = BenchData {
            file: name.into(),
            order,
        };
        DataSet::load(&data, dir.path()).map_err(|e| e.to_string())
    }

    fn ids(rows: &mut Rows, count: usize) -> Vec<Value> {
        (0..count).map(|_| rows.take()["id"].clone()).collect()
    }

    #[test]
    fn csv_rows_are_taken_in_order_and_wrap_around() {
        let set = load(
            "p.CSV",
            "\u{feff}id, name\n1,\"a, b\"\n2,c\n",
            DataOrder::Sequential,
        )
        .unwrap();
        assert_eq!(set.first()["name"], json!("a, b"));
        assert_eq!(ids(&mut Rows::new(set), 3), ["1", "2", "1"]);
    }

    #[test]
    fn json_rows_keep_their_types() {
        let set = load(
            "p.json",
            r#"[{"id": 1, "x": true}, {"id": 2}]"#,
            DataOrder::Sequential,
        )
        .unwrap();
        assert_eq!(set.first()["id"], json!(1));
        assert_eq!(
            Value::Object(set.common_row()),
            json!({"id": 1}),
            "a column missing in one row is not common"
        );
    }

    #[test]
    fn a_seed_repeats_the_random_order() {
        let content: String = std::iter::once("id\n".to_string())
            .chain((0..100).map(|i| format!("{i}\n")))
            .collect();
        let set = load("p.csv", &content, DataOrder::Random).unwrap();
        let draw = || {
            reset_for_test(Some(7));
            let drawn = ids(&mut Rows::new(set.clone()), 20);
            reset_for_test(None);
            drawn
        };
        let first = draw();
        assert_eq!(first, draw());
        let in_order: Vec<Value> = (0..20).map(|i| json!(i.to_string())).collect();
        assert_ne!(first, in_order);
    }

    #[test]
    fn a_file_that_cannot_feed_requests_is_an_error() {
        for (name, content, problem) in [
            ("p.csv", "id\n", "has no rows"),
            ("p.csv", "", "has no rows"),
            ("p.json", "[]", "has no rows"),
            ("p.csv", "id,name\n1\n", "line: 2"),
            ("p.csv", "id,\n1,2\n", "without a name"),
            ("p.csv", "id,id\n1,2\n", "'id' twice"),
            ("p.json", "{\"id\": 1}", "list of objects"),
            ("p.json", "[1]", "list of objects"),
            ("p.json", "[", "EOF"),
            ("p.txt", "id\n1\n", ".csv or .json"),
        ] {
            let error = load(name, content, DataOrder::Sequential).unwrap_err();
            assert!(error.contains(problem), "{content:?}: {error}");
        }
        let missing = BenchData {
            file: "missing.csv".into(),
            order: DataOrder::Sequential,
        };
        let error = DataSet::load(&missing, Path::new(".")).unwrap_err();
        assert!(error.to_string().contains("missing.csv"));
    }
}
