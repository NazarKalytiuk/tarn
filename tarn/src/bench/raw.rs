//! `--export raw=PATH`: one CSV line per measured request.

use super::stats::Sample;
use std::cell::RefCell;
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const COLUMNS: [&str; 13] = [
    "elapsed_ms",
    "file",
    "test",
    "step",
    "data_row",
    "status",
    "success",
    "latency_ms",
    "ttfb_ms",
    "body_read_ms",
    "wire_bytes",
    "decoded_bytes",
    "error",
];

/// Writes each request as it finishes.
///
/// The metrics of the `Server-Timing` header get a column each, but which
/// there are is known only at the end: until then a line has their values
/// after its own columns, and [`RawExport::finish`] completes the table.
pub struct RawExport {
    path: PathBuf,
    writer: RefCell<csv::Writer<Box<dyn Write>>>,
    /// Names of the metrics, in the order of their columns.
    metrics: RefCell<Vec<String>>,
    error: RefCell<Option<String>>,
}

impl RawExport {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        let file = File::create(path)?;
        Ok(Self::new(path, Box::new(BufWriter::new(file))))
    }

    fn new(path: &Path, out: Box<dyn Write>) -> Self {
        let export = Self {
            path: path.to_path_buf(),
            writer: RefCell::new(csv::WriterBuilder::new().flexible(true).from_writer(out)),
            metrics: RefCell::default(),
            error: RefCell::default(),
        };
        export.write(COLUMNS);
        export
    }

    fn write<T: AsRef<[u8]>>(&self, record: impl IntoIterator<Item = T>) {
        if let Err(e) = self.writer.borrow_mut().write_record(record) {
            self.error.borrow_mut().get_or_insert(e.to_string());
        }
    }

    pub fn sample(&self, at: Duration, file: &str, test: &str, step: &str, sample: &Sample) {
        let ms = |time: Duration| (time.as_micros() as f64 / 1000.0).to_string();
        let mut record = vec![
            at.as_millis().to_string(),
            file.to_string(),
            test.to_string(),
            step.to_string(),
            sample.data_row.map(|r| r.to_string()).unwrap_or_default(),
            sample.status.to_string(),
            sample.error.is_none().to_string(),
            ms(sample.latency),
            ms(sample.ttfb),
            ms(sample.body_read),
            sample.wire_bytes.to_string(),
            sample.decoded_bytes.to_string(),
            sample.error.clone().unwrap_or_default(),
        ];
        let mut metrics = self.metrics.borrow_mut();
        for (name, value) in &sample.server_timings {
            let column = metrics.iter().position(|known| known == name);
            let column = column.unwrap_or_else(|| {
                metrics.push(name.clone());
                metrics.len() - 1
            });
            let column = COLUMNS.len() + column;
            if record.len() <= column {
                record.resize(column + 1, String::new());
            }
            record[column] = ((value * 1000.0).round() / 1000.0).to_string();
        }
        self.write(record);
    }

    /// Complete the file, and report the first line that could not be
    /// written.
    pub fn finish(self) -> Result<(), String> {
        let flushed = self.writer.into_inner().flush().map_err(|e| e.to_string());
        if let Some(error) = self.error.into_inner() {
            return Err(error);
        }
        flushed?;
        let metrics = self.metrics.into_inner();
        if metrics.is_empty() {
            return Ok(());
        }
        add_columns(&self.path, &metrics).map_err(|e| e.to_string())
    }
}

/// Put the names of `metrics` into the header of the table at `path`, and
/// make every line as long as it.
fn add_columns(path: &Path, metrics: &[String]) -> Result<(), csv::Error> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let complete = path.with_file_name(name);
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(BufReader::new(File::open(path)?));
    let mut writer = csv::Writer::from_path(&complete)?;
    let mut header = reader.headers()?.clone();
    for metric in metrics {
        header.push_field(&format!("st_{metric}"));
    }
    writer.write_record(&header)?;
    let mut line = csv::StringRecord::new();
    while reader.read_record(&mut line)? {
        while line.len() < header.len() {
            line.push_field("");
        }
        writer.write_record(&line)?;
    }
    writer.flush()?;
    std::fs::rename(&complete, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(server_timings: &[(&str, f64)]) -> Sample {
        Sample {
            status: 200,
            latency: Duration::from_micros(1_234),
            ttfb: Duration::from_micros(1_000),
            server_timings: server_timings
                .iter()
                .map(|(name, ms)| (name.to_string(), *ms))
                .collect(),
            ..Sample::default()
        }
    }

    fn export(samples: &[Sample]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw.csv");
        let raw = RawExport::create(&path).unwrap();
        for sample in samples {
            raw.sample(Duration::from_millis(7), "a, b.yaml", "", "get", sample);
        }
        raw.finish().unwrap();
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "nothing else is left behind");
        let text = std::fs::read_to_string(path).unwrap();
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn a_request_is_a_line() {
        let with_row = Sample {
            data_row: Some(4),
            error: Some("a \"bad\" one".into()),
            ..sample(&[])
        };
        assert_eq!(
            export(&[sample(&[]), with_row]),
            [
                COLUMNS.join(","),
                "7,\"a, b.yaml\",,get,,200,true,1.234,1,0,0,0,".into(),
                "7,\"a, b.yaml\",,get,4,200,false,1.234,1,0,0,0,\"a \"\"bad\"\" one\"".into(),
            ]
        );
    }

    #[test]
    fn metrics_of_the_server_get_a_column_each() {
        let lines = export(&[
            sample(&[]),
            sample(&[("db", 3.0)]),
            sample(&[("app", 0.12345), ("db", 4.5)]),
        ]);
        let ends: Vec<_> = lines
            .iter()
            .map(|line| line.rsplit(',').take(3).collect::<Vec<_>>())
            .collect();
        assert_eq!(
            ends,
            [
                ["st_app", "st_db", "error"],
                ["", "", ""],
                ["", "3", ""],
                ["0.123", "4.5", ""],
            ]
        );
    }

    #[test]
    fn a_failed_write_is_reported() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let raw = RawExport::new(Path::new("raw.csv"), Box::new(Full));
        let error = raw.finish().unwrap_err();
        assert!(error.contains("disk full"), "{error}");
    }

    #[test]
    fn a_file_that_is_gone_at_the_end_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw.csv");
        let raw = RawExport::create(&path).unwrap();
        raw.sample(Duration::ZERO, "a", "", "get", &sample(&[("db", 1.0)]));
        std::fs::remove_file(&path).unwrap();
        assert!(raw.finish().is_err());
    }
}
