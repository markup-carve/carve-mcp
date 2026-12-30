//! The 0.1 source upgrader is a command of the JavaScript CLI only.
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const INSTALL_HINT: &str = "carve_upgrade needs the JavaScript Carve CLI; install it with \"npm install -g @markup-carve/carve\" and put it first on PATH.";

/// A copy of the source only this user can read, gone when dropped.
struct PrivateCopy(PathBuf);

impl PrivateCopy {
    fn create(source: &str) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let name = format!(
            "carve-mcp-{}-{time}-{}.crv",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let path = std::env::temp_dir().join(name);
        let mut file = options.open(&path)?;
        let copy = Self(path);
        file.write_all(source.as_bytes())?;
        Ok(copy)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct UpgradeCli {
    program: OsString,
    script: Option<PathBuf>,
}

struct CliOutput {
    status: i32,
    source_read: bool,
    stdout: String,
    stderr: String,
}

impl CliOutput {
    /// Exit 1 reports records that need a person; every other failure has no usable result.
    fn is_result(&self) -> bool {
        self.source_read && matches!(self.status, 0 | 1)
    }
}

impl UpgradeCli {
    fn locate() -> Self {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../node_modules/@markup-carve/carve/dist/cli.js");
        if script.is_file() {
            return Self {
                program: "node".into(),
                script: Some(script),
            };
        }
        // npm installs a .cmd shim on Windows, which a bare name does not find.
        let program = if cfg!(windows) { "carve.cmd" } else { "carve" };
        Self {
            program: program.into(),
            script: None,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.script);
        command
    }

    fn run(&self, source: &str, report: bool) -> Result<CliOutput, String> {
        let mut command = self.command();
        command.arg("upgrade");
        if report {
            command.arg("--json");
        }
        command.arg("-");
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| match error.kind() {
                ErrorKind::NotFound => INSTALL_HINT.to_string(),
                _ => format!("The Carve CLI did not start: {error}. {INSTALL_HINT}"),
            })?;
        let written = child
            .stdin
            .take()
            .ok_or("Upgrade CLI has no standard input")?
            .write_all(source.as_bytes());
        // A CLI that refuses its arguments exits without reading; its message says why.
        let source_read = match written {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::BrokenPipe => false,
            Err(error) => return Err(error.to_string()),
        };
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        if output.stdout.len() > 8_000_000 || output.stderr.len() > 8_000_000 {
            return Err("Carve upgrade CLI output exceeded the 8000000-byte limit.".into());
        }
        Ok(CliOutput {
            status: output.status.code().unwrap_or(-1),
            source_read,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// The version line of a `carve` that belongs to an engine without the upgrader.
    fn other_engine(&self) -> Option<String> {
        let output = self.command().arg("--version").output().ok()?;
        let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        ["carve-rs ", "carve-php "]
            .iter()
            .any(|engine| version.starts_with(engine))
            .then_some(version)
    }

    /// Whether `upgrade --write` takes the result. The JSON report does not say it for an
    /// explained difference: the CLI also explains previews that it never writes.
    fn writes(&self, source: &str, value: &str) -> Result<bool, String> {
        let failed = |error: std::io::Error| format!("carve upgrade could not be checked: {error}");
        let copy = PrivateCopy::create(source).map_err(failed)?;
        let output = self
            .command()
            .args(["upgrade", "--json", "--write"])
            .arg(copy.path())
            .output()
            .map_err(failed)?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "carve upgrade could not be checked ({}): {}",
                output.status,
                stderr.trim()
            ));
        }
        let written = fs::read(copy.path()).map_err(failed)?;
        Ok(written == value.as_bytes())
    }

    fn upgrade(&self, source: &str) -> Result<Value, String> {
        let rewritten = self.run(source, false)?;
        let report = self.run(source, true)?;
        if !rewritten.is_result() || !report.is_result() {
            if let Some(engine) = self.other_engine() {
                return Err(format!(
                    "The carve command on PATH is {engine}, which has no upgrade command. {INSTALL_HINT}"
                ));
            }
            return Err(failure(&[&rewritten, &report]));
        }
        let mut result = read_report(&report.stdout, &rewritten.stdout)
            .ok_or_else(|| failure(&[&report, &rewritten]))?;
        let writable = match result["check"].as_str() {
            Some("pass") => true,
            Some("explained") => self.writes(source, &rewritten.stdout)?,
            _ => false,
        };
        result["writable"] = json!(writable);
        Ok(result)
    }
}

pub(crate) fn upgrade(source: &str) -> Result<Value, String> {
    UpgradeCli::locate().upgrade(source)
}

/// The first message of the runs, or the status of the first that failed.
fn failure(runs: &[&CliOutput]) -> String {
    let message = runs
        .iter()
        .filter(|run| !run.is_result())
        .chain(runs)
        .map(|run| run.stderr.trim())
        .find(|message| !message.is_empty());
    if let Some(message) = message {
        return format!("carve upgrade failed: {message}");
    }
    let status = runs
        .iter()
        .find(|run| !run.is_result())
        .map_or(0, |run| run.status);
    format!("carve upgrade failed: the command ended with status {status} and no usable output.")
}

fn read_report(report: &str, value: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(report).ok()?;
    let file = parsed["files"].as_array()?.first()?;
    Some(json!({
        "value": value,
        "changed": file["changed"] == true,
        "check": file["check"].as_str().unwrap_or("unknown"),
        "records": file["records"].as_array().cloned().unwrap_or_default(),
        "engine01": parsed["engine01"].as_str().unwrap_or(""),
    }))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn cli(name: &str, body: &str) -> UpgradeCli {
        let directory =
            std::env::temp_dir().join(format!("carve-mcp-upgrade-{}-{name}", std::process::id()));
        fs::create_dir_all(&directory).expect("scratch directory");
        let script = directory.join("carve");
        fs::write(&script, body).expect("write the fake CLI");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("mark executable");
        // Run through sh, so no freshly written file is executed itself.
        UpgradeCli {
            program: "sh".into(),
            script: Some(script),
        }
    }

    #[test]
    fn another_engines_cli_is_named_also_when_it_never_reads_the_source() {
        let cli = cli(
            "other-engine",
            "if [ \"$1\" = --version ]; then echo 'carve-rs 0.2.3'; exit 0; fi\n\
             echo 'carve[input-unreadable]: upgrade: No such file' >&2; exit 2\n",
        );
        let error = cli.upgrade(&"a".repeat(900_000)).unwrap_err();
        assert!(error.contains("is carve-rs 0.2.3"), "{error}");
        assert!(
            error.contains("npm install -g @markup-carve/carve"),
            "{error}"
        );
    }

    #[test]
    fn an_error_of_the_javascript_cli_is_passed_on() {
        let cli = cli(
            "javascript",
            "if [ \"$1\" = --version ]; then echo 'carve-js 0.2.3'; exit 0; fi\n\
             cat >/dev/null; echo 'too deep' >&2; exit 2\n",
        );
        assert_eq!(
            cli.upgrade("a\n").unwrap_err(),
            "carve upgrade failed: too deep"
        );
    }

    #[test]
    fn a_rewrite_that_stops_early_is_no_result() {
        for stop in ["exit 3", "exit 0"] {
            let cli = cli(
                &stop.replace(' ', "-"),
                &format!(
                    "case \"$*\" in\n\
                     --version) echo 'carve-js 0.2.3';;\n\
                     *--json*) cat >/dev/null; echo '{{\"files\":[{{\"check\":\"pass\"}}]}}';;\n\
                     *) {stop};;\n\
                     esac\n"
                ),
            );
            let error = cli.upgrade(&"a".repeat(900_000)).unwrap_err();
            assert!(error.starts_with("carve upgrade failed: "), "{error}");
        }
    }

    #[test]
    fn a_report_that_is_no_json_shows_why_the_cli_stopped() {
        let cli = cli(
            "no-json",
            "if [ \"$1\" = --version ]; then echo 'carve-js 0.2.3'; exit 0; fi\n\
             cat >/dev/null; echo 'Cannot find module' >&2; exit 1\n",
        );
        assert_eq!(
            cli.upgrade("a\n").unwrap_err(),
            "carve upgrade failed: Cannot find module"
        );
    }

    #[test]
    fn an_explained_result_is_writable_only_when_the_cli_writes_it() {
        for (write, writable) in [("printf 'new\\n' > \"$4\"", true), (":", false)] {
            let cli = cli(
                &format!("explained-{writable}"),
                &format!(
                    "case \"$*\" in\n\
                     *--write*) {write};;\n\
                     *--json*) cat >/dev/null; echo '{{\"files\":[{{\"changed\":true,\"check\":\"explained\"}}]}}';;\n\
                     *) cat >/dev/null; echo new;;\n\
                     esac\nexit 1\n"
                ),
            );
            let result = cli.upgrade("old\n").expect("a result");
            assert_eq!(result["writable"], json!(writable));
            assert_eq!(result["value"], json!("new\n"));
        }
    }

    #[test]
    fn a_failed_check_is_no_answer() {
        let cli = cli(
            "failed-check",
            "case \"$*\" in\n\
             *--write*) echo 'disk full' >&2; exit 2;;\n\
             *--json*) cat >/dev/null; echo '{\"files\":[{\"check\":\"explained\"}]}';;\n\
             *) cat >/dev/null; echo new;;\n\
             esac\nexit 1\n",
        );
        let error = cli.upgrade("old\n").unwrap_err();
        assert!(error.ends_with("disk full"), "{error}");
    }

    #[test]
    fn a_missing_cli_names_the_package_to_install() {
        let cli = UpgradeCli {
            program: "carve-mcp-no-such-command".into(),
            script: None,
        };
        assert_eq!(cli.upgrade("a\n").unwrap_err(), INSTALL_HINT);
    }
}
