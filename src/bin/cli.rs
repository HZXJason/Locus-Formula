//! Offline CLI. Formula source never supplies a path or a process argument.
#![forbid(unsafe_code)]

#[path = "cli/catalog.rs"]
mod catalog;
#[path = "cli/files.rs"]
mod files;
#[path = "cli/hub.rs"]
mod hub;
#[path = "cli/policy.rs"]
mod policy;
#[path = "cli/verify.rs"]
mod verify;

use locus_formula::{formula, EngineError, FormulaError, Inputs, Program};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{env, io::Write, path::Path, process::ExitCode};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = r#"locus-formula COMMAND [--json] [--output NEWFILE]

  check SOURCE [--params JSON]
  run SOURCE --input BARS [--params JSON] [--clock utc-1m]
  verify SOURCE [--input BARS] [--params JSON] [--clock utc-1m]
  check-repaint SOURCE [--input BARS] [--params JSON] [--clock utc-1m]
  functions [NAME]
  capabilities
  hub inspect SOURCE
  hub validate PACKAGE
  version

Use '-' once for stdin. BARS is a CSV table or JSON array with time (UTC ms),
open, high, low, close, volume. Outputs are JSON by default.
Example: echo 'Fast: EMA(C, 9); Slow: EMA(C, 21);' | locus-formula verify -"#;

type Result<T> = std::result::Result<T, Failure>;
struct Failure {
    exit: u8,
    diagnostic: Value,
    report: Option<Box<Value>>,
}

impl Failure {
    fn new(exit: u8, code: &'static str, why: impl ToString) -> Self {
        Self {
            exit,
            diagnostic: json!({"severity":"error", "code":code, "message":why.to_string()}),
            report: None,
        }
    }

    fn at(mut self, line: usize, column: usize) -> Self {
        self.diagnostic["line"] = json!(line);
        self.diagnostic["column"] = json!(column);
        self
    }

    fn evidence(mut self, data: Value) -> Self {
        self.report = Some(Box::new(data));
        self
    }

    fn usage(why: impl ToString) -> Self {
        Self::new(2, "USAGE", why)
    }
    fn io(why: impl ToString) -> Self {
        Self::new(2, "IO", why)
    }
    fn limit(why: impl ToString) -> Self {
        Self::new(4, "RESOURCE_LIMIT", why)
    }
}

impl From<FormulaError> for Failure {
    fn from(error: FormulaError) -> Self {
        let text = error.message.to_ascii_lowercase();
        let code = if text.contains("unknown function") {
            "UNKNOWN_FUNCTION"
        } else if text.contains("unknown identifier") || text.contains("unknown variable") {
            "UNKNOWN_IDENTIFIER"
        } else if text.contains("limit") || text.contains("too many") || text.contains("exceeds") {
            "COMPILE_LIMIT"
        } else {
            "COMPILE_ERROR"
        };
        Failure::new(3, code, error.message).at(error.line, error.column)
    }
}

impl From<EngineError> for Failure {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::Compile(e) => e.into(),
            EngineError::Runtime(ref e) => {
                let mut issue =
                    Self::new(4, "RUNTIME_ERROR", &error).at(e.error.line, e.error.column);
                issue.diagnostic["bar"] = json!(e.bar_index);
                issue.diagnostic["time"] = json!(e.time);
                issue
            }
            EngineError::EventLost => Self::new(5, "EVENT_LOST", error),
            EngineError::ClockGrid => Self::new(4, "CLOCK_GRID", error),
            EngineError::EmptySample => Self::new(2, "EMPTY_INPUT", error),
            EngineError::NoSeries => Self::new(4, "EXECUTION_ERROR", error),
            EngineError::HostRequired(e) => {
                let code = if e.message.contains("future data") {
                    "FUTURE_DATA_RISK"
                } else {
                    "HOST_REQUIRED"
                };
                Self::new(4, code, e.message).at(e.line, e.column)
            }
            EngineError::Order(_) => Self::new(4, "TIME_ORDER", error),
            EngineError::InvalidBar(_) => Self::new(4, "INVALID_BAR", error),
            EngineError::Budget(_) => Self::limit(error),
            EngineError::UnknownInput(_) | EngineError::InvalidInput(_) => {
                Self::new(3, "INVALID_INPUT", error)
            }
            _ => Self::new(4, "EXECUTION_ERROR", error),
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Stamp the executing artifact separately from the content under test.
fn build_sha256() -> Result<String> {
    let mut file =
        std::fs::File::open(env::current_exe().map_err(Failure::io)?).map_err(Failure::io)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(Failure::io)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Default)]
struct Command {
    args: Vec<String>,
    input: Option<String>,
    params: Option<String>,
    output: Option<String>,
    clock: Option<String>,
}

impl Command {
    fn parse() -> Result<Self> {
        let mut args = env::args_os()
            .skip(1)
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| Failure::usage("Arguments must be UTF-8"))
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter();
        let mut parsed = Self::default();
        while let Some(arg) = args.next() {
            let dest = match arg.as_str() {
                "--json" => continue,
                "--input" => &mut parsed.input,
                "--params" => &mut parsed.params,
                "--output" => &mut parsed.output,
                "--clock" => &mut parsed.clock,
                "-V" | "--version" | "--help" | "-h" | "-" => {
                    parsed.args.push(arg);
                    continue;
                }
                _ if arg.starts_with('-') => {
                    return Err(Failure::usage(format!("Unknown option {arg}")))
                }
                _ => {
                    parsed.args.push(arg);
                    continue;
                }
            };
            if dest.is_some() {
                return Err(Failure::usage(format!("Duplicate option {arg}")));
            }
            *dest = Some(
                args.next()
                    .filter(|s| !s.starts_with("--") && !s.is_empty())
                    .ok_or_else(|| Failure::usage(format!("Expected a value for {arg}")))?,
            );
        }
        let action = parsed.args.first().map(String::as_str).unwrap_or_default();
        let execute = matches!(action, "run" | "verify" | "check-repaint");
        if !execute && (parsed.input.is_some() || parsed.clock.is_some())
            || !(execute || action == "check") && parsed.params.is_some()
            || parsed.clock.as_ref().is_some_and(|clock| clock != "utc-1m")
            || action == "run" && parsed.input.is_none()
            || parsed.input.as_deref() == Some("-") && parsed.args.get(1).is_some_and(|s| s == "-")
        {
            return Err(Failure::usage(HELP));
        }
        Ok(parsed)
    }

    fn dispatch(&self) -> Result<Value> {
        let args = self.args.iter().map(String::as_str).collect::<Vec<_>>();
        let params: Inputs = self
            .params
            .as_deref()
            .map(files::params)
            .transpose()?
            .unwrap_or_default();
        match args.as_slice() {
            [] | ["-h" | "--help" | "help"] => Ok(json!({"help":HELP})),
            ["version" | "--version" | "-V"] => {
                Ok(json!({"version":VERSION,"engineBuildSha256":build_sha256()?}))
            }
            ["capabilities"] => Ok(json!({
                "language":1, "core":locus_formula::capabilities(), "pine":"partial v5/v6 indicator input",
                "commands":["check","run","verify","check-repaint","functions","capabilities","hub inspect","hub validate","version"],
                "bars":["csv","json"], "time":"UTC integer milliseconds",
                "defaultVerificationFixture":"wave-v1", "chartClock":"utc-1m (explicit for file data)",
                "hubPolicy":policy::VERSION, "limits": {
                    "sourceBytes":formula::MAX_FORMULA_SOURCE_BYTES,"outputs":formula::MAX_FORMULA_OUTPUTS,
                    "instructions":formula::MAX_FORMULA_OPS,"history":formula::MAX_FORMULA_HISTORY,
                    "dataBytes":files::MAX_DATA, "bars":files::MAX_BARS, "verificationBars":verify::MAX_VERIFICATION_BARS,
                    "cells":verify::MAX_CELLS, "plannedWork":verify::MAX_WORK
                }
            })),
            ["functions"] => catalog::lookup(None),
            ["functions", name] => catalog::lookup(Some(name)),
            ["hub", "inspect", file] => policy::inspect(&files::source(file, policy::MAX_BYTES)?),
            ["hub", "validate", path] => hub::validate(Path::new(path)),
            [action @ ("check" | "run" | "verify" | "check-repaint"), file] => {
                let source = files::source(file, formula::MAX_FORMULA_SOURCE_BYTES)?;
                let program = Program::compile(&source, &params).map_err(|error| {
                    let issue = Failure::from(error);
                    let mut evidence=json!({"sourceSha256":sha256(source.as_bytes()),"params":params,
                        "verdict":"FAIL","analysis":action});
                    if *action=="check-repaint" {
                        evidence["status"]=json!("inconclusive");
                        evidence["hints"]=json!(verify::hints(&source));
                    }
                    issue.evidence(evidence)
                })?;
                if *action == "check" {
                    let p = program.compiled();
                    return Ok(json!({
                        "valid":true,"verdict":"PASS","overrides":params,"mode":p.mode,"header":p.header,"params":p.params,"outputs":p.outputs,
                        "requests":p.request_dependencies(),"feeds":p.feed_requests(),
                        "display":p.chart_context(),"liveTargets":p.live_request_targets().count(),
                        "usage":{"instructions":p.instruction_count(),"stateBytes":p.streaming_tree_bytes(),
                                 "warmup":p.recommended_warmup,"recommendedWarmupBars":p.recommended_warmup_bars()},
                        "sourceSha256":sha256(source.as_bytes()),
                    }));
                }
                let data = self.input.as_deref().map(files::bars).transpose()?;
                verify::execute(
                    action,
                    &source,
                    &params,
                    &program,
                    data,
                    self.clock.is_some(),
                )
            }
            _ => Err(Failure::usage(HELP)),
        }
    }
}

fn envelope(result: Result<Value>) -> (u8, Value) {
    let (status, mut body, diagnostics) = match result {
        Ok(body) => (0, body, json!([])),
        Err(failure) => (
            failure.exit,
            failure.report.map_or_else(|| json!({}), |r| *r),
            json!([failure.diagnostic]),
        ),
    };
    body["schema"] = json!(1);
    body["engineVersion"] = json!(VERSION);
    body["success"] = json!(status == 0);
    body["diagnostics"] = diagnostics;
    (status, body)
}

fn emit(mut writer: impl Write, report: &Value) -> Result<()> {
    serde_json::to_writer(&mut writer, report).map_err(Failure::io)?;
    writer.write_all(b"\n").map_err(Failure::io)?;
    writer.flush().map_err(Failure::io)
}

fn main() -> ExitCode {
    let parsed = Command::parse();
    let output = parsed.as_ref().ok().and_then(|c| c.output.clone());
    let experiment = parsed.as_ref().is_ok_and(|cmd| {
        matches!(
            cmd.args.first().map(String::as_str),
            Some("verify" | "check-repaint" | "check")
        )
    });
    let (status, mut body) = envelope(parsed.and_then(|c| c.dispatch()));
    if experiment && status != 0 && body.get("verdict").is_none() {
        body["verdict"] = json!("INCONCLUSIVE");
    }
    if let Some(path) = output.filter(|p| p != "-") {
        if let Err(issue) = std::fs::File::create_new(path)
            .map_err(Failure::io)
            .and_then(|f| emit(std::io::BufWriter::new(f), &body))
        {
            let _ = emit(std::io::stdout().lock(), &envelope(Err(issue)).1);
            return ExitCode::from(2);
        }
    } else if emit(std::io::stdout().lock(), &body).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(status)
}
