# Tarn Conformance Suite

Tarn ships a small public conformance suite under [`tarn/tests/conformance/manifest.json`](../tarn/tests/conformance/manifest.json).

Goals:

- keep core `.tarn.yaml` parsing behavior stable across releases
- make example coverage part of the public compatibility surface
- expose a concrete suite that downstream packagers and contributors can run locally

## What it covers

Every `.tarn.yaml` under `examples/` and every `tarn init` template in `tarn/init-scaffolds/`, each in one of three modes:

- `canonical`: the file parses, and `tarn fmt` leaves it byte-for-byte unchanged
- `parse`: the file parses (files with comments, which `tarn fmt` does not rewrite)
- `format`: formatting the file produces YAML that parses again

## How to run it

```bash
cargo test -p tarn --test conformance_test
```

CI runs the suite in its own workflow, `.github/workflows/conformance.yml`, on every push and pull request to `main`; its status is the README's conformance badge, and a release tag cannot ship unless it passes.
