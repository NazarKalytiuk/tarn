//! A Tarn project: the directory a test file belongs to, its
//! `tarn.config.yaml`, and everything a run takes from them. The CLI,
//! the MCP server and the language server prepare files through this
//! module, so a file runs the same way from each.

use crate::config::{self, TarnConfig};
use crate::env;
use crate::error::TarnError;
use crate::model::{HttpTransportConfig, TestFile};
use crate::runner::RunOptions;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A project root and its configuration.
#[derive(Debug, Clone)]
pub struct Project {
    /// The nearest directory with `tarn.config.yaml` or a default env
    /// file, else the directory the search started from.
    pub root_dir: PathBuf,
    pub config: TarnConfig,
}

impl Project {
    /// The project containing `start` (a file or a directory). Also
    /// freezes the faker seed for the process from `TARN_FAKER_SEED` or
    /// the config's `faker.seed`, before any interpolation runs.
    pub fn discover(start: &Path) -> Result<Project, TarnError> {
        let start = absolute_path(start);
        let search_root = if start.is_file() {
            start.parent().map(Path::to_path_buf).unwrap_or(start)
        } else {
            start
        };
        Project::at(config::find_project_root(&search_root).unwrap_or(search_root))
    }

    /// The project rooted at `root_dir`, without searching upwards.
    /// Freezes the faker seed like [`Project::discover`].
    pub fn at(root_dir: PathBuf) -> Result<Project, TarnError> {
        let config = config::load_config(&root_dir)?;
        crate::faker::init_seed_from_sources(config.faker.as_ref().and_then(|f| f.seed));
        Ok(Project { root_dir, config })
    }

    /// Fill what `test_file` leaves unset from the project: request
    /// defaults (headers per name, auth, timeouts, redirects, retries and
    /// their delay and backoff, delay, compression, `bench:` settings one
    /// by one) and the redaction policy.
    pub fn apply_defaults(&self, test_file: &mut TestFile) {
        let project_defaults = self.config.request_defaults();
        let defaults = test_file
            .defaults
            .get_or_insert_with(|| project_defaults.clone());

        for (key, value) in &project_defaults.headers {
            defaults
                .headers
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        if defaults.auth.is_none() {
            defaults.auth = project_defaults.auth.clone();
        }
        if defaults.timeout.is_none() {
            defaults.timeout = project_defaults.timeout;
        }
        if defaults.connect_timeout.is_none() {
            defaults.connect_timeout = project_defaults.connect_timeout;
        }
        if defaults.follow_redirects.is_none() {
            defaults.follow_redirects = project_defaults.follow_redirects;
        }
        if defaults.max_redirs.is_none() {
            defaults.max_redirs = project_defaults.max_redirs;
        }
        if defaults.retries.is_none() {
            defaults.retries = project_defaults.retries;
        }
        if defaults.retry_delay.is_none() {
            defaults.retry_delay = project_defaults.retry_delay.clone();
        }
        if defaults.retry_backoff.is_none() {
            defaults.retry_backoff = project_defaults.retry_backoff;
        }
        if defaults.delay.is_none() {
            defaults.delay = project_defaults.delay.clone();
        }
        if defaults.compressed.is_none() {
            defaults.compressed = project_defaults.compressed;
        }
        defaults.bench = match (defaults.bench.take(), &project_defaults.bench) {
            (Some(own), Some(project)) => Some(own.over(project)),
            (own, project) => own.or_else(|| project.clone()),
        };

        if defaults.openapi.is_none() {
            defaults.openapi = project_defaults.openapi;
        }

        if test_file.openapi.is_none() {
            let document = self.config.openapi.as_ref();
            test_file.openapi =
                document.map(|path| self.root_dir.join(path).to_string_lossy().into_owned());
        }
        if test_file.redaction.is_none() {
            test_file.redaction = self.config.redaction.clone();
        }
    }

    /// The environment a file with the `inline` `env:` block runs with:
    /// that block, the project's env files and named environment, then
    /// `cli_vars`.
    pub fn resolve_env(
        &self,
        inline: &HashMap<String, String>,
        env_name: Option<&str>,
        cli_vars: &[(String, String)],
    ) -> Result<HashMap<String, String>, TarnError> {
        env::resolve_env_with_profiles(
            inline,
            env_name,
            cli_vars,
            &self.root_dir,
            &self.config.env_file,
            &self.config.environments,
        )
    }

    /// The project's transport settings (proxy, TLS, HTTP version)
    /// under the caller's: a value the caller sets wins.
    pub fn http_transport(&self, caller: &HttpTransportConfig) -> HttpTransportConfig {
        HttpTransportConfig::merge(&self.config.http_transport(), caller)
    }

    /// `caller` with the project's run settings: its transport (the
    /// caller's values win) and `fail_fast_within_test` (either side
    /// turns it on).
    ///
    /// `allow_exec` stays the caller's: the CLI trusts the project's
    /// `allow_exec: true`, an agent must opt in per call. So does where
    /// fixtures go, which belongs to the run, not to each file.
    pub fn run_options(&self, caller: &RunOptions) -> RunOptions {
        RunOptions {
            http: self.http_transport(&caller.http),
            fail_fast_within_test: caller.fail_fast_within_test
                || self.config.fail_fast_within_test,
            ..caller.clone()
        }
    }
}

/// A test file ready to run as `tarn run` would run it.
#[derive(Debug, Clone)]
pub struct PreparedFile {
    /// The file with the project's defaults and redaction applied.
    pub test_file: TestFile,
    pub env: HashMap<String, String>,
    pub opts: RunOptions,
}

/// Prepare `test_file`, loaded from `path`, with the project the file
/// belongs to: [`Project::apply_defaults`], [`Project::resolve_env`] and
/// [`Project::run_options`].
pub fn prepare_file(
    path: &Path,
    mut test_file: TestFile,
    env_name: Option<&str>,
    cli_vars: &[(String, String)],
    opts: &RunOptions,
) -> Result<PreparedFile, TarnError> {
    let project = Project::discover(path.parent().unwrap_or(Path::new(".")))?;
    project.apply_defaults(&mut test_file);
    let env = project.resolve_env(&test_file.env, env_name, cli_vars)?;
    Ok(PreparedFile {
        opts: project.run_options(opts),
        test_file,
        env,
    })
}

/// `path` made absolute against the current directory, without `.`
/// components (`/repo/./tests` is `/repo/tests`). `..` is kept: dropping
/// it lexically would be wrong across symlinks.
pub fn absolute_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    absolute.components().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Defaults;
    use crate::parser;

    fn project(config: TarnConfig) -> Project {
        Project {
            root_dir: PathBuf::from("."),
            config,
        }
    }

    #[test]
    fn run_options_layer_the_project_under_the_caller() {
        let project = Project {
            root_dir: PathBuf::from("/work/api"),
            config: TarnConfig {
                fail_fast_within_test: true,
                allow_exec: true,
                insecure: true,
                ..TarnConfig::default()
            },
        };
        let caller = RunOptions {
            verbose: true,
            ..RunOptions::default()
        };
        let opts = project.run_options(&caller);
        assert!(opts.fail_fast_within_test);
        assert!(opts.http.insecure);
        assert!(opts.verbose, "the caller's own options are kept");
        assert!(
            !opts.allow_exec,
            "the project's allow_exec is the caller's decision"
        );
        assert_eq!(opts.fixtures.workspace_root, PathBuf::from("."));

        // The project cannot turn off what the caller asked for.
        let project = Project {
            root_dir: PathBuf::from("."),
            config: TarnConfig::default(),
        };
        let caller = RunOptions {
            allow_exec: true,
            fail_fast_within_test: true,
            ..RunOptions::default()
        };
        let opts = project.run_options(&caller);
        assert!(opts.allow_exec && opts.fail_fast_within_test);
    }

    #[test]
    fn at_reads_the_config_without_searching_upwards() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tarn.config.yaml"), "test_dir: suite\n").unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir_all(&nested).unwrap();

        assert_eq!(
            Project::at(dir.path().into()).unwrap().config.test_dir,
            "suite"
        );
        assert_eq!(
            Project::at(nested.clone()).unwrap().config.test_dir,
            "tests"
        );
        assert_eq!(Project::discover(&nested).unwrap().root_dir, dir.path());
    }

    #[test]
    fn absolute_path_drops_current_dir_components() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(absolute_path(Path::new(".")), cwd);
        assert_eq!(absolute_path(Path::new("./a/./b")), cwd.join("a").join("b"));
        // An absolute path keeps its root (`/`, or `D:\` on Windows, where
        // `/x` alone is relative to the current drive) and its `..`.
        let root = cwd.ancestors().last().unwrap();
        assert_eq!(
            absolute_path(&root.join("x/./y/../z")),
            root.join("x").join("y").join("..").join("z")
        );
    }

    #[test]
    fn a_broken_config_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tarn.config.yaml"), "test_dri: suite\n").unwrap();
        let err = Project::at(dir.path().into()).unwrap_err();
        assert!(err.to_string().contains("test_dri"), "{err}");
    }

    #[test]
    fn prepare_file_applies_the_files_own_project() {
        let dir = tempfile::tempdir().unwrap();
        let api = dir.path().join("api");
        std::fs::create_dir_all(api.join("tests")).unwrap();
        std::fs::write(
            api.join("tarn.config.yaml"),
            "fail_fast_within_test: true\ndefaults:\n  headers: { X-Team: api }\nredaction:\n  headers: [x-secret]\n",
        )
        .unwrap();
        std::fs::write(api.join("tarn.env.yaml"), "base_url: http://api\n").unwrap();
        let path = api.join("tests/health.tarn.yaml");
        std::fs::write(
            &path,
            "name: h\nsteps:\n  - name: s\n    request: { method: GET, url: \"{{ env.base_url }}\" }\n",
        )
        .unwrap();

        let test_file = parser::parse_file(&path).unwrap();
        let prepared = prepare_file(
            &path,
            test_file,
            None,
            &[("extra".into(), "1".into())],
            &RunOptions::default(),
        )
        .unwrap();
        assert_eq!(prepared.env["base_url"], "http://api");
        assert_eq!(prepared.env["extra"], "1");
        assert_eq!(
            prepared.test_file.defaults.unwrap().headers["X-Team"],
            "api"
        );
        assert!(prepared
            .test_file
            .redaction
            .unwrap()
            .headers
            .iter()
            .any(|h| h == "x-secret"));
        assert!(prepared.opts.fail_fast_within_test);
    }

    #[test]
    fn resolve_env_uses_project_root_config() {
        let dir = tempfile::tempdir().unwrap();
        let tests_dir = dir.path().join("suite");
        std::fs::create_dir_all(&tests_dir).unwrap();
        std::fs::write(
            dir.path().join("tarn.config.yaml"),
            "test_dir: suite\nenv_file: custom.env.yaml\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("custom.env.yaml"),
            "base_url: http://from-root\n",
        )
        .unwrap();

        let test_path = tests_dir.join("health.tarn.yaml");
        std::fs::write(
            &test_path,
            "name: Health\nsteps:\n  - name: GET\n    request:\n      method: GET\n      url: \"{{ env.base_url }}/health\"\n",
        )
        .unwrap();

        let test_file = parser::parse_file(&test_path).unwrap();
        let env = Project::discover(test_path.parent().unwrap())
            .unwrap()
            .resolve_env(&test_file.env, None, &[])
            .unwrap();

        assert_eq!(env.get("base_url").unwrap(), "http://from-root");
    }

    #[test]
    fn resolve_env_finds_default_env_root_without_config() {
        let dir = tempfile::tempdir().unwrap();
        let tests_dir = dir.path().join("tests");
        std::fs::create_dir_all(&tests_dir).unwrap();
        std::fs::write(
            dir.path().join("tarn.env.yaml"),
            "base_url: http://from-root\n",
        )
        .unwrap();

        let test_path = tests_dir.join("health.tarn.yaml");
        std::fs::write(
            &test_path,
            "name: Health\nsteps:\n  - name: GET\n    request:\n      method: GET\n      url: \"{{ env.base_url }}/health\"\n",
        )
        .unwrap();

        let test_file = parser::parse_file(&test_path).unwrap();
        let env = Project::discover(test_path.parent().unwrap())
            .unwrap()
            .resolve_env(&test_file.env, None, &[])
            .unwrap();

        assert_eq!(env.get("base_url").unwrap(), "http://from-root");
    }

    #[test]
    fn apply_defaults_fills_missing_timeout_and_retries() {
        let mut test_file = TestFile {
            version: None,
            name: "test".into(),
            description: None,
            tags: vec![],
            openapi_operation_ids: None,
            openapi: None,
            env: Default::default(),
            redaction: None,
            defaults: Some(Defaults {
                headers: Default::default(),
                auth: None,
                timeout: None,
                connect_timeout: None,
                follow_redirects: None,
                max_redirs: None,
                retries: None,
                retry_delay: None,
                retry_backoff: None,
                delay: None,
                compressed: None,
                bench: None,
                openapi: None,
            }),
            setup: vec![],
            teardown: vec![],
            after_each: vec![],
            tests: Default::default(),
            steps: vec![],
            cookies: None,
            serial_only: false,
            group: None,
        };

        project(TarnConfig {
            test_dir: "tests".into(),
            env_file: "tarn.env.yaml".into(),
            timeout: 1234,
            retries: 2,
            parallel: true,
            defaults: None,
            openapi: None,
            redaction: None,
            environments: Default::default(),
            proxy: None,
            no_proxy: None,
            cacert: None,
            cert: None,
            key: None,
            insecure: false,
            fail_fast_within_test: false,
            parallel_opt_in: None,
            allow_exec: false,
            faker: None,
            runs_retention: 20,
        })
        .apply_defaults(&mut test_file);

        let defaults = test_file.defaults.unwrap();
        assert_eq!(defaults.timeout, Some(1234));
        assert_eq!(defaults.retries, Some(2));
    }

    #[test]
    fn apply_defaults_preserves_file_level_values() {
        let mut test_file = TestFile {
            version: None,
            name: "test".into(),
            description: None,
            tags: vec![],
            openapi_operation_ids: None,
            openapi: None,
            env: Default::default(),
            redaction: None,
            defaults: Some(Defaults {
                headers: Default::default(),
                auth: None,
                timeout: Some(5000),
                connect_timeout: None,
                follow_redirects: None,
                max_redirs: None,
                retries: Some(4),
                retry_delay: None,
                retry_backoff: None,
                delay: None,
                compressed: None,
                bench: None,
                openapi: None,
            }),
            setup: vec![],
            teardown: vec![],
            after_each: vec![],
            tests: Default::default(),
            steps: vec![],
            cookies: None,
            serial_only: false,
            group: None,
        };

        project(TarnConfig {
            test_dir: "tests".into(),
            env_file: "tarn.env.yaml".into(),
            timeout: 1234,
            retries: 2,
            parallel: false,
            openapi: Some("api/openapi.yaml".into()),
            defaults: Some(crate::config::ProjectDefaults {
                headers: [("X-Project".into(), "1".into())].into(),
                connect_timeout: Some(250),
                follow_redirects: Some(false),
                max_redirs: Some(3),
                delay: Some("100ms".into()),
                ..Default::default()
            }),
            redaction: Some(crate::model::RedactionConfig {
                headers: vec!["authorization".into()],
                replacement: "[hidden]".into(),
                env_vars: vec![],
                captures: vec![],
            }),
            environments: Default::default(),
            proxy: None,
            no_proxy: None,
            cacert: None,
            cert: None,
            key: None,
            insecure: false,
            fail_fast_within_test: false,
            parallel_opt_in: None,
            allow_exec: false,
            faker: None,
            runs_retention: 20,
        })
        .apply_defaults(&mut test_file);

        let defaults = test_file.defaults.unwrap();
        assert_eq!(defaults.timeout, Some(5000));
        assert_eq!(defaults.retries, Some(4));
        assert_eq!(defaults.connect_timeout, Some(250));
        assert_eq!(defaults.follow_redirects, Some(false));
        assert_eq!(defaults.max_redirs, Some(3));
        assert_eq!(defaults.delay.as_deref(), Some("100ms"));
        assert_eq!(
            defaults.headers.get("X-Project").map(String::as_str),
            Some("1")
        );
        assert_eq!(test_file.redaction.unwrap().replacement, "[hidden]");
    }

    #[test]
    fn http_transport_prefers_cli_values() {
        let config = TarnConfig {
            test_dir: "tests".into(),
            env_file: "tarn.env.yaml".into(),
            timeout: 10000,
            retries: 0,
            parallel: false,
            defaults: None,
            openapi: None,
            redaction: None,
            environments: Default::default(),
            proxy: Some("http://project-proxy:8080".into()),
            no_proxy: Some("project.local".into()),
            cacert: Some("project-ca.pem".into()),
            cert: Some("project-cert.pem".into()),
            key: Some("project-key.pem".into()),
            insecure: false,
            fail_fast_within_test: false,
            parallel_opt_in: None,
            allow_exec: false,
            faker: None,
            runs_retention: 20,
        };

        let transport = project(config).http_transport(&HttpTransportConfig {
            proxy: Some("http://cli-proxy:9090".into()),
            no_proxy: Some("cli.local".into()),
            cacert: Some("cli-ca.pem".into()),
            cert: Some("cli-cert.pem".into()),
            key: Some("cli-key.pem".into()),
            insecure: true,
            http_version: None,
            compressed: false,
        });

        assert_eq!(transport.proxy.as_deref(), Some("http://cli-proxy:9090"));
        assert_eq!(transport.no_proxy.as_deref(), Some("cli.local"));
        assert_eq!(transport.cacert.as_deref(), Some("cli-ca.pem"));
        assert_eq!(transport.cert.as_deref(), Some("cli-cert.pem"));
        assert_eq!(transport.key.as_deref(), Some("cli-key.pem"));
        assert!(transport.insecure);
    }

    #[test]
    fn http_transport_uses_project_defaults() {
        let config = TarnConfig {
            test_dir: "tests".into(),
            env_file: "tarn.env.yaml".into(),
            timeout: 10000,
            retries: 0,
            parallel: false,
            defaults: None,
            openapi: None,
            redaction: None,
            environments: Default::default(),
            proxy: Some("http://project-proxy:8080".into()),
            no_proxy: Some("localhost".into()),
            cacert: Some("project-ca.pem".into()),
            cert: Some("project-cert.pem".into()),
            key: Some("project-key.pem".into()),
            insecure: true,
            fail_fast_within_test: false,
            parallel_opt_in: None,
            allow_exec: false,
            faker: None,
            runs_retention: 20,
        };

        let transport = project(config).http_transport(&HttpTransportConfig::default());

        assert_eq!(
            transport.proxy.as_deref(),
            Some("http://project-proxy:8080")
        );
        assert_eq!(transport.no_proxy.as_deref(), Some("localhost"));
        assert_eq!(transport.cacert.as_deref(), Some("project-ca.pem"));
        assert_eq!(transport.cert.as_deref(), Some("project-cert.pem"));
        assert_eq!(transport.key.as_deref(), Some("project-key.pem"));
        assert!(transport.insecure);
    }

    #[test]
    fn bench_defaults_and_compression_are_layered_field_by_field() {
        let apply = |file: &str| {
            let config: TarnConfig = serde_yaml::from_str("test_dir: tests").unwrap();
            let config = TarnConfig {
                defaults: Some(
                    serde_yaml::from_str(
                        "compressed: true\nbench: { requests: 50, concurrency: 4, p95: '< 1s' }",
                    )
                    .unwrap(),
                ),
                ..config
            };
            let mut test_file: TestFile = serde_yaml::from_str(file).unwrap();
            project(config).apply_defaults(&mut test_file);
            test_file.defaults.unwrap()
        };
        let untouched = apply("name: x\nsteps: []");
        assert_eq!(untouched.compressed, Some(true));
        assert_eq!(untouched.bench.unwrap().requests, Some(50));

        let own = apply(
            "name: x\nsteps: []\ndefaults: { compressed: false, bench: { duration: 5s, p95: '< 2s' } }",
        );
        assert_eq!(own.compressed, Some(false));
        let bench = own.bench.unwrap();
        assert_eq!(bench.duration.as_deref(), Some("5s"));
        assert_eq!(bench.requests, None, "a duration replaces a number");
        assert_eq!(bench.concurrency, Some(4));
        assert_eq!(bench.p95.as_deref(), Some("< 2s"));
    }
}
