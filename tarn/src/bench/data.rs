//! Rows for `{{ data.COLUMN }}`: a CSV or JSON file from which each
//! request of a benchmark takes one row.

use crate::data_file::{self, Row};
use crate::error::TarnError;
use crate::faker::with_rng;
use crate::model::{BenchData, DataOrder, Step, TestFile};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use std::path::Path;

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
        let rows = data_file::load(&path).map_err(|problem| {
            TarnError::Config(format!("bench data file {}: {problem}", path.display()))
        })?;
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

    /// The next row and its position in the file, counted from 1.
    pub fn take(&mut self) -> (u64, Row) {
        let index = match self.set.order {
            DataOrder::Sequential => {
                let index = self.next;
                self.next = (index + 1) % self.set.rows.len();
                index
            }
            DataOrder::Random => self.rng.random_range(0..self.set.rows.len()),
        };
        (index as u64 + 1, self.set.rows[index].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::faker::reset_for_test;
    use serde_json::{json, Value};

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
        (0..count).map(|_| rows.take().1["id"].clone()).collect()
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
        assert_eq!(ids(&mut Rows::new(set.clone()), 3), ["1", "2", "1"]);
        let mut rows = Rows::new(set);
        let positions = [(); 3].map(|()| rows.take().0);
        assert_eq!(positions, [1, 2, 1], "counted from 1");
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
            serde_json::to_value(set.common_row()).unwrap(),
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
    fn a_file_that_cannot_feed_requests_is_an_error_naming_it() {
        let error = load("p.csv", "id\n", DataOrder::Sequential).unwrap_err();
        assert!(error.contains("bench data file "), "{error}");
        assert!(error.ends_with("p.csv: has no rows"), "{error}");
    }
}
