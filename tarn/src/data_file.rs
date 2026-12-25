//! Rows of a CSV or JSON data file: the cases of a parameterized test
//! (`cases: { file: ... }`) and the rows of a benchmark (`bench.data`).

use indexmap::IndexMap;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// One row: column name to value, in the order of the file. CSV values
/// are strings, JSON values keep their type.
pub type Row = IndexMap<String, Value>;

/// Read the rows of the file at `path`, CSV or JSON by its extension.
/// There is always at least one; the error says what is wrong without
/// naming the file.
pub fn load(path: &Path) -> Result<Vec<Row>, String> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let parse = match extension.as_deref() {
        Some("csv") => csv_rows,
        Some("json") => json_rows,
        _ => return Err("must end in .csv or .json".into()),
    };
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let rows = parse(text.trim_start_matches('\u{feff}'))?;
    if rows.is_empty() {
        return Err("has no rows".into());
    }
    Ok(rows)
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
    let value: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let is_rows = value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_object));
    if !is_rows {
        return Err("must be a list of objects, such as [{\"id\": 1}]".into());
    }
    // Read again as rows: a `Value` object does not keep its key order.
    serde_json::from_str(text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn load_text(name: &str, content: &str) -> Result<Vec<Row>, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        load(&path)
    }

    fn values(rows: Vec<Row>) -> Value {
        serde_json::to_value(rows).unwrap()
    }

    #[test]
    fn csv_values_are_text_and_a_byte_order_mark_is_dropped() {
        let rows = load_text("p.CSV", "\u{feff}id, name\n1,\"a, b\"\n2,\n").unwrap();
        assert_eq!(
            values(rows),
            json!([{"id": "1", "name": "a, b"}, {"id": "2", "name": ""}])
        );
    }

    #[test]
    fn json_values_keep_their_types() {
        let text = r#"[{"id": 1, "x": true, "tags": ["a"]}, {"id": null}]"#;
        let rows = load_text("p.json", text).unwrap();
        assert_eq!(values(rows), serde_json::from_str::<Value>(text).unwrap());
    }

    #[test]
    fn columns_keep_the_order_of_the_file() {
        for (name, content) in [
            ("p.csv", "user,code,active\nann,200,true\n"),
            (
                "p.json",
                r#"[{"user": "ann", "code": 200, "active": true}]"#,
            ),
        ] {
            let rows = load_text(name, content).unwrap();
            let columns: Vec<&String> = rows[0].keys().collect();
            assert_eq!(columns, ["user", "code", "active"], "{name}");
        }
    }

    #[test]
    fn a_file_without_usable_rows_says_why() {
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
            let error = load_text(name, content).unwrap_err();
            assert!(error.contains(problem), "{content:?}: {error}");
        }
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let error = load(Path::new("/nonexistent/p.csv")).unwrap_err();
        assert!(!error.is_empty());
        assert!(
            !error.contains("p.csv"),
            "the caller names the file: {error}"
        );
    }
}
