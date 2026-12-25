//! The results as one self-contained page: no server, no network. The
//! page draws itself from the same JSON that `--format json` prints.

use crate::report::html::embed_json;
use serde::Serialize;

const CSS: &str = include_str!("report.css");
const JS: &str = include_str!("report.js");

pub fn render(report: &impl Serialize) -> Result<String, String> {
    let data = serde_json::to_string(report).map_err(|e| e.to_string())?;
    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Tarn benchmark</title>
<style>
{CSS}</style>
</head>
<body>
<main id="report"></main>
<footer>Tarn {version}, {time}</footer>
<script type="application/json" id="data">{data}</script>
<script>
{JS}</script>
</body>
</html>
"#,
        version = env!("CARGO_PKG_VERSION"),
        time = chrono::Local::now().format("%Y-%m-%d %H:%M %:z"),
        data = embed_json(&data),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::report::tests::{plan, result};
    use crate::bench::report::SingleReport;
    use serde_json::Value;

    fn data_of(page: &str) -> Value {
        let start = "<script type=\"application/json\" id=\"data\">";
        let (_, rest) = page.split_once(start).unwrap();
        let (data, _) = rest.split_once("</script>").unwrap();
        serde_json::from_str(data).unwrap()
    }

    #[test]
    fn the_page_holds_the_same_data_as_the_json() {
        let report = SingleReport {
            result: result(&plan("p95: '< 1s'"), &[10, 20], 1),
            comparison: None,
        };
        let page = render(&report).unwrap();
        assert_eq!(data_of(&page), serde_json::to_value(&report).unwrap());
    }

    #[test]
    fn text_from_a_server_cannot_leave_the_data() {
        let mut one = result(&plan("{}"), &[10], 0);
        let hostile = "</script><script>alert(1)</script><!--";
        one.errors = vec![hostile.into()];
        let page = render(&SingleReport {
            result: one,
            comparison: None,
        })
        .unwrap();
        assert_eq!(page.matches("</script>").count(), 2, "only our own");
        assert_eq!(data_of(&page)["errors"][0], hostile);
    }

    #[test]
    fn the_page_asks_nothing_of_the_network() {
        for source in [CSS, JS] {
            let without_svg = source.replace("http://www.w3.org/2000/svg", "");
            assert!(!without_svg.contains("http"));
            assert!(!without_svg.contains("@import") && !without_svg.contains("url("));
        }
        assert!(!JS.contains("innerHTML"), "all text goes in as text");
    }
}
