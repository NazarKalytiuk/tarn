//! Every `tarn` subcommand is in the README's CLI reference, so a new
//! command cannot ship undocumented.

use std::path::Path;
use std::process::Command;

/// The subcommand names `tarn --help` lists.
fn subcommands() -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_tarn"))
        .arg("--help")
        .output()
        .expect("run tarn --help");
    let help = String::from_utf8(output.stdout).expect("utf-8 help");
    help.lines()
        .skip_while(|line| !line.starts_with("Commands:"))
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| *name != "help")
        .map(str::to_owned)
        .collect()
}

/// The README's `## CLI Reference` overview block.
fn readme_cli_reference() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../README.md");
    // Git for Windows may check the file out with CRLF line endings.
    let readme = std::fs::read_to_string(&path)
        .expect("read README.md")
        .replace("\r\n", "\n");
    let section = readme
        .split("\n## CLI Reference\n")
        .nth(1)
        .expect("README has a CLI Reference section");
    let block = section
        .split("```")
        .nth(1)
        .expect("the section opens with a code block");
    block.to_owned()
}

#[test]
fn help_lists_the_subcommands() {
    let names = subcommands();
    assert!(names.contains(&"run".to_owned()), "{names:?}");
    assert!(names.contains(&"runs".to_owned()), "{names:?}");
}

#[test]
fn every_subcommand_is_in_the_readme_cli_reference() {
    let reference = readme_cli_reference();
    let missing: Vec<String> = subcommands()
        .into_iter()
        .filter(|name| {
            !reference.lines().any(|line| {
                line.starts_with(&format!("tarn {name} ")) || line == format!("tarn {name}")
            })
        })
        .collect();
    assert!(
        missing.is_empty(),
        "subcommands missing from README's CLI Reference: {missing:?}"
    );
}

#[test]
fn every_subcommand_has_a_section_on_the_site_cli_reference() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/site/cli-reference.html");
    let page = std::fs::read_to_string(&path).expect("read the site CLI reference");
    let missing: Vec<String> = subcommands()
        .into_iter()
        .filter(|name| !page.contains(&format!("<h2 id=\"tarn-{name}\">tarn {name}</h2>")))
        .collect();
    assert!(
        missing.is_empty(),
        "subcommands missing from docs/site/cli-reference.html: {missing:?}"
    );
}
