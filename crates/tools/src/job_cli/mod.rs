//! ほかのプログラムからツールを呼ぶための 4 つの入口。
//!
//! - `--describe-json`: 引数定義を JSON で出す ([`describe`])。
//! - `--validate-only`: 引数だけを検証し、結果を JSON で出す ([`Validation`])。
//! - `--job-status-file <PATH>`: 実行中の状態を JSON のファイルに書き続ける ([`Job`])。
//! - `--job-stop-file <PATH>`: ファイルが現れたら穏やかな停止を始める ([`Job`])。
//!
//! ツールは `Cli::parse()` の代わりに [`parse`] を呼び、検証関数の後に [`start_job`] を呼ぶ。
//! 4 つの引数はツールの `Cli` には足さない。コマンドラインに 4 つのどれも無い実行は、
//! ツールの元の引数定義だけで解釈するので `Cli::parse()` と同じ動きになる。

mod describe;
mod spec;
mod status;
mod validation;

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Args as _, FromArgMatches as _, Parser};

pub use describe::{DESCRIBE_SCHEMA, ToolDescription, check_spec, describe};
pub use spec::{ArgSpec, Danger, Gui, ResumeMode, Role, Section, ToolSpec, Unit, ValueRange};
pub use status::{
    Artifact, ArtifactRole, Job, JobGuard, JobState, MAX_ARTIFACTS, Outcome, ProgressUnit,
    STATUS_SCHEMA, StatusFile, StopFlag,
};
pub use validation::{
    DeferredCheck, ErrorCode, Issue, MAX_PLAN_INPUTS, OnExisting, OutputKind, Plan, PlanInput,
    PlanOutput, VALIDATION_SCHEMA, Validation, ValidationReport,
};

const DESCRIBE_FLAG: &str = "--describe-json";
const VALIDATE_FLAG: &str = "--validate-only";

/// 4 つの入口の引数。[`parse`] がツールの引数定義に足して解釈する。
#[derive(clap::Args, Clone, Debug, Default)]
pub struct JobArgs {
    /// 引数定義を JSON で標準出力に出して終わる。この引数 1 つだけで呼ぶ。
    #[arg(long, hide = true, exclusive = true)]
    pub describe_json: bool,

    /// 引数だけを検証し、結果を JSON で標準出力に出して終わる。
    #[arg(long, hide = true)]
    pub validate_only: bool,

    /// 実行中の状態を JSON で書き続けるファイル。
    #[arg(long, hide = true, value_name = "PATH")]
    pub job_status_file: Option<PathBuf>,

    /// このファイルが現れたら、Ctrl-C の 1 回目と同じ穏やかな停止を始める。
    #[arg(long, hide = true, value_name = "PATH")]
    pub job_stop_file: Option<PathBuf>,
}

/// [`parse`] が返す、実行の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    /// 検証関数を通した後、[`start_job`] が結果を出して終わる。
    ValidateOnly,
}

/// [`parse`] の結果。
pub struct Invocation<C> {
    pub cli: C,
    pub job: JobArgs,
    pub mode: Mode,
}

const JOB_FLAGS: [&str; 4] = [
    DESCRIBE_FLAG,
    VALIDATE_FLAG,
    "--job-status-file",
    "--job-stop-file",
];

/// ツールの引数定義に 4 つの入口の引数を足した定義。
pub(crate) fn with_job_args(command: clap::Command) -> clap::Command {
    if command.get_arguments().any(|arg| arg.get_id() == "describe_json") {
        return command;
    }
    // derive の `augment_args` は `JobArgs` の説明文で about を上書きするので、ツールのものに戻す。
    let about = command.get_about().cloned();
    let long_about = command.get_long_about().cloned();
    let restore = |text: Option<clap::builder::StyledStr>| match text {
        Some(text) => clap::builder::Resettable::Value(text),
        None => clap::builder::Resettable::Reset,
    };
    JobArgs::augment_args(command)
        .about(restore(about))
        .long_about(restore(long_about))
}

fn is_describe_request(args: &[OsString]) -> bool {
    matches!(args, [_, only] if only == DESCRIBE_FLAG)
}

fn options_before_separator(args: &[OsString]) -> impl Iterator<Item = &OsString> {
    args.iter().skip(1).take_while(|arg| *arg != "--")
}

fn is_validate_request(args: &[OsString]) -> bool {
    options_before_separator(args).any(|arg| arg == VALIDATE_FLAG)
}

/// 4 つの入口の引数がコマンドラインにあるか。
fn uses_job_args(args: &[OsString]) -> bool {
    options_before_separator(args).any(|arg| {
        let arg = arg.to_string_lossy();
        JOB_FLAGS.iter().any(|flag| {
            arg.strip_prefix(flag)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })
    })
}

fn print_json(value: &impl serde::Serialize) {
    match serde_json::to_string(value) {
        Ok(json) => println!("{json}"),
        Err(error) => {
            eprintln!("error: failed to serialize JSON: {error}");
            std::process::exit(1);
        }
    }
}

/// clap のエラーが指す引数の id を、`--long` の形から引く。
fn parse_error_args(error: &clap::Error, command: &clap::Command) -> Vec<String> {
    let mut mentioned: Vec<&str> = Vec::new();
    for kind in [ContextKind::InvalidArg, ContextKind::PriorArg] {
        match error.get(kind) {
            Some(ContextValue::String(text)) => mentioned.push(text),
            Some(ContextValue::Strings(texts)) => {
                mentioned.extend(texts.iter().map(String::as_str));
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    for text in mentioned {
        let Some(long) = text
            .split_whitespace()
            .next()
            .and_then(|token| token.strip_prefix("--"))
            .map(|token| token.split('=').next().unwrap_or(token))
        else {
            continue;
        };
        if let Some(arg) = command.get_arguments().find(|arg| arg.get_long() == Some(long)) {
            let id = arg.get_id().as_str().to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn parse_failure_report(error: &clap::Error, command: &clap::Command) -> ValidationReport {
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    ) {
        return ValidationReport::parse_failure(
            Vec::new(),
            format!("{VALIDATE_FLAG} cannot be used with --help or --version"),
        );
    }
    let rendered = error.render().to_string();
    let body = rendered.split("\n\nUsage:").next().unwrap_or(&rendered);
    let body = body.split("\n\nFor more information").next().unwrap_or(body).trim();
    let message = body.strip_prefix("error: ").unwrap_or(body).to_string();
    ValidationReport::parse_failure(parse_error_args(error, command), message)
}

enum ParseFailure {
    /// `--validate-only` のときの clap の失敗。JSON にして終わる。
    Report(Box<ValidationReport>),
    /// それ以外の clap の失敗。clap の出し方のまま終わる。
    Clap(Box<clap::Error>),
}

fn parse_with_job_args<C: Parser>(args: Vec<OsString>) -> Result<Invocation<C>, ParseFailure> {
    let validate = is_validate_request(&args);
    let mut command = with_job_args(C::command());
    let parsed = command.clone().try_get_matches_from(args).and_then(|matches| {
        Ok((C::from_arg_matches(&matches)?, JobArgs::from_arg_matches(&matches)?))
    });
    match parsed {
        Ok((cli, job)) => Ok(Invocation {
            cli,
            job,
            mode: if validate {
                Mode::ValidateOnly
            } else {
                Mode::Run
            },
        }),
        Err(error) => {
            let error = error.format(&mut command);
            if validate {
                command.build();
                Err(ParseFailure::Report(Box::new(parse_failure_report(&error, &command))))
            } else {
                Err(ParseFailure::Clap(Box::new(error)))
            }
        }
    }
}

/// コマンドラインを解釈する。`Cli::parse()` の代わりに呼ぶ。
///
/// - 4 つの入口の引数がコマンドラインに無ければ、ツールの元の定義のまま `Cli::parse()` と
///   同じ解釈をする (エラーの文面と候補の提示も変わらない)。
/// - `--describe-json` 1 つだけなら、引数定義を出して終了コード 0 で終わる。
/// - `--validate-only` があれば、clap の失敗も JSON にして終了コード 2 で終わる。
///   解釈できたら `Mode::ValidateOnly` を返す。
pub fn parse<C: Parser>(spec: &ToolSpec) -> Invocation<C> {
    let args: Vec<OsString> = std::env::args_os().collect();
    if is_describe_request(&args) {
        print_json(&describe(C::command(), spec));
        std::process::exit(0);
    }
    if !uses_job_args(&args) {
        return Invocation {
            cli: C::parse_from(args),
            job: JobArgs::default(),
            mode: Mode::Run,
        };
    }
    match parse_with_job_args(args) {
        Ok(invocation) => invocation,
        Err(ParseFailure::Clap(error)) => error.exit(),
        Err(ParseFailure::Report(report)) => exit_with_report(&report),
    }
}

fn exit_with_report(report: &ValidationReport) -> ! {
    for issue in &report.errors {
        eprintln!("error: {}", issue.message);
    }
    print_json(report);
    std::process::exit(report.exit_code());
}

/// 状態ファイル・停止要求ファイルを使い始められなかった理由。
#[derive(Debug)]
pub struct JobStartError(String);

impl std::fmt::Display for JobStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JobStartError {}

impl From<JobStartError> for std::io::Error {
    fn from(error: JobStartError) -> Self {
        std::io::Error::other(error)
    }
}

/// 検証の結果を受けて、ジョブの報告を始める。検証関数の直後に呼ぶ。
///
/// - `Mode::ValidateOnly` なら、検証の結果を標準出力に出して終わる (終了コードは `ok` なら 0、
///   そうでなければ 2)。状態ファイルは書かない。
/// - `Mode::Run` なら、状態ファイル・停止要求ファイルのパスが入力・出力先と重ならないことを
///   確かめてから見張りを始める。重なるときは何も書かずに `Err` を返す。
///
/// 返す [`JobGuard`] は `&Job` として各処理へ渡せる。
pub fn start_job<P, E: std::fmt::Display>(
    spec: &ToolSpec,
    job: &JobArgs,
    mode: Mode,
    mut validation: Validation,
    prepared: &Result<P, E>,
) -> Result<JobGuard, JobStartError> {
    let conflicts = validation.job_path_conflicts(job);
    if mode == Mode::ValidateOnly {
        for message in conflicts {
            validation.strict_error(
                ErrorCode::OutputConflict,
                &["job_status_file", "job_stop_file"],
                message,
            );
        }
        let error = prepared.as_ref().err().map(|error| format!("{error:#}"));
        exit_with_report(&validation.into_report_with_message(error));
    }
    if let Some(message) = conflicts.into_iter().next() {
        return Err(JobStartError(message));
    }
    Job::start(spec.name, job)
        .map(JobGuard::new)
        .map_err(|error| JobStartError(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    #[derive(Parser, Debug)]
    #[command(name = "sample", about = "sample tool")]
    struct SampleCli {
        /// 入力
        #[arg(short, long)]
        input: PathBuf,
        /// 件数
        #[arg(long, default_value_t = 3, conflicts_with = "all")]
        count: u32,
        #[arg(long)]
        all: bool,
        #[arg(long, value_enum, default_value_t = SampleMode::Fast)]
        mode: SampleMode,
        #[arg(long = "opt", num_args = 1..)]
        options: Option<Vec<String>>,
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        native: Option<bool>,
        #[arg(long, requires = "input", allow_negative_numbers = true)]
        ratio: Option<f64>,
        #[arg(long, value_delimiter = ',')]
        ids: Vec<u8>,
    }

    #[derive(clap::ValueEnum, Clone, Copy, Debug)]
    enum SampleMode {
        /// 速い
        Fast,
        Slow,
    }

    const SAMPLE_SPEC: ToolSpec = ToolSpec {
        name: "sample_tool",
        resume_mode: ResumeMode::None,
        resume_args: &[],
        args: &[
            ArgSpec::new("input")
                .role(Role::InputFile)
                .file_kinds(&["psv"])
                .section(Section::Io),
            ArgSpec::new("count").unit(Unit::Records).range(Some(1.0), None),
            ArgSpec::new("all"),
            ArgSpec::new("mode"),
            ArgSpec::new("options").role(Role::UsiOption),
            ArgSpec::new("native").default_missing("true"),
            ArgSpec::new("ratio").requires(&["input"]),
            ArgSpec::new("ids"),
        ],
    };

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn described() -> serde_json::Value {
        serde_json::to_value(describe(SampleCli::command(), &SAMPLE_SPEC)).unwrap()
    }

    fn arg<'a>(json: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
        json["command"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .find(|arg| arg["id"] == id)
            .unwrap_or_else(|| panic!("arg {id}"))
    }

    #[test]
    fn describe_request_needs_the_flag_alone() {
        assert!(is_describe_request(&os(&["tool", "--describe-json"])));
        assert!(!is_describe_request(&os(&["tool"])));
        assert!(!is_describe_request(&os(&["tool", "--describe-json", "--all"])));
    }

    fn parse_job(args: &[&str]) -> Result<Invocation<SampleCli>, Box<ValidationReport>> {
        match parse_with_job_args::<SampleCli>(os(args)) {
            Ok(invocation) => Ok(invocation),
            Err(ParseFailure::Report(report)) => Err(report),
            Err(ParseFailure::Clap(error)) => panic!("unexpected clap exit: {error}"),
        }
    }

    #[test]
    fn describe_with_other_args_is_a_clap_error() {
        let Err(ParseFailure::Clap(error)) =
            parse_with_job_args::<SampleCli>(os(&["tool", "--describe-json", "--input", "a"]))
        else {
            panic!("expected a clap error");
        };
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn job_args_are_unknown_to_the_plain_definition() {
        assert!(!uses_job_args(&os(&["tool", "--input", "a", "--validate-onl"])));
        assert!(!uses_job_args(&os(&["tool", "--", "--validate-only"])));
        assert!(uses_job_args(&os(&["tool", "--job-status-file=s.json"])));
        assert!(uses_job_args(&os(&["tool", "--job-stop-file", "stop"])));
        let error = SampleCli::try_parse_from(["tool", "--input", "a", "--validate-onl"])
            .unwrap_err()
            .to_string();
        assert!(!error.contains("--validate-only"), "{error}");
        assert!(SampleCli::try_parse_from(["tool", "--input", "a", "--validate-only"]).is_err());
    }

    #[test]
    fn validate_request_is_only_seen_before_double_dash() {
        assert!(is_validate_request(&os(&["tool", "--input", "a", "--validate-only"])));
        assert!(!is_validate_request(&os(&["tool", "--", "--validate-only"])));
        assert!(!is_validate_request(&os(&["--validate-only"])));
    }

    #[test]
    fn describe_top_level_shape() {
        let json = described();
        assert_eq!(json["schema"], 1);
        assert_eq!(json["tool"], "sample_tool");
        assert_eq!(json["package_version"], env!("CARGO_PKG_VERSION"));
        assert!(json["build"].get("commit").is_some());
        assert!(json["build"]["features"].is_array());
        assert_eq!(json["capabilities"]["validate_only"], true);
        assert_eq!(json["capabilities"]["job_status_file"], true);
        assert_eq!(json["capabilities"]["job_stop_file"], true);
        assert_eq!(json["capabilities"]["resume"]["mode"], "none");
        assert_eq!(json["command"]["name"], "sample_tool");
        assert_eq!(json["command"]["about"], "sample tool");
        assert!(json["command"]["long_about"].is_null());
        assert_eq!(json["command"]["subcommands"], serde_json::json!([]));
        assert_eq!(json["command"]["subcommand_required"], false);
        let ids: Vec<&str> = json["command"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "input",
                "count",
                "all",
                "mode",
                "options",
                "native",
                "ratio",
                "ids",
                "describe_json",
                "validate_only",
                "job_status_file",
                "job_stop_file"
            ]
        );
    }

    #[test]
    fn describe_arg_kinds_and_values() {
        let json = described();

        let input = arg(&json, "input");
        assert_eq!(input["long"], "input");
        assert_eq!(input["short"], "i");
        assert_eq!(input["positional"], false);
        assert!(input["index"].is_null());
        assert_eq!(input["help"], "入力");
        assert_eq!(input["required"], true);
        assert!(input["default"].is_null());
        assert_eq!(input["value"]["kind"], "path");
        assert_eq!(input["value"]["min_values"], 1);
        assert_eq!(input["value"]["max_values"], 1);
        assert_eq!(input["value"]["repeatable"], false);
        assert_eq!(input["ui"]["role"], "input_file");
        assert_eq!(input["ui"]["file_kinds"], serde_json::json!(["psv"]));
        assert_eq!(input["ui"]["section"], "io");
        assert_eq!(input["ui"]["gui"], "allowed");
        assert_eq!(input["available"], true);
        assert!(input["unavailable_reason"].is_null());

        let count = arg(&json, "count");
        assert_eq!(count["value"]["kind"], "int");
        assert_eq!(count["default"], serde_json::json!(["3"]));
        assert_eq!(count["conflicts_with"], serde_json::json!(["all"]));
        assert_eq!(arg(&json, "all")["conflicts_with"], serde_json::json!(["count"]));
        assert_eq!(count["value"]["range"]["min"], 1.0);
        assert!(count["value"]["range"]["max"].is_null());
        assert_eq!(count["ui"]["unit"], "records");

        let all = arg(&json, "all");
        assert_eq!(all["value"]["kind"], "flag");
        assert_eq!(all["value"]["min_values"], 0);
        assert_eq!(all["value"]["max_values"], 0);
        assert!(all["default"].is_null());
        assert_eq!(all["ui"]["role"], "plain");
        assert_eq!(all["ui"]["section"], "advanced");

        let mode = arg(&json, "mode");
        assert_eq!(mode["value"]["kind"], "enum");
        assert_eq!(
            mode["value"]["possible_values"],
            serde_json::json!([
                { "name": "fast", "help": "速い" },
                { "name": "slow", "help": null }
            ])
        );
        assert_eq!(mode["default"], serde_json::json!(["fast"]));

        let options = arg(&json, "options");
        assert_eq!(options["long"], "opt");
        assert_eq!(options["value"]["kind"], "string");
        assert_eq!(options["value"]["min_values"], 1);
        assert!(options["value"]["max_values"].is_null());
        assert_eq!(options["value"]["repeatable"], true);
        assert_eq!(options["ui"]["role"], "usi_option");

        let native = arg(&json, "native");
        assert_eq!(native["value"]["kind"], "bool");
        assert_eq!(native["value"]["min_values"], 0);
        assert_eq!(native["value"]["max_values"], 1);
        assert_eq!(native["value"]["default_missing"], "true");
        assert_eq!(native["value"]["possible_values"], serde_json::json!([]));

        let ratio = arg(&json, "ratio");
        assert_eq!(ratio["value"]["kind"], "float");
        assert_eq!(ratio["requires"], serde_json::json!(["input"]));
        assert!(ratio["value"]["range"].is_null());

        let ids = arg(&json, "ids");
        assert_eq!(ids["value"]["delimiter"], ",");
        assert_eq!(ids["value"]["range"]["min"], 0.0);
    }

    #[test]
    fn job_args_are_internal_and_hidden() {
        let json = described();
        for id in [
            "describe_json",
            "validate_only",
            "job_status_file",
            "job_stop_file",
        ] {
            let job_arg = arg(&json, id);
            assert_eq!(job_arg["hidden"], true, "{id}");
            assert_eq!(job_arg["ui"]["gui"], "internal", "{id}");
            assert_eq!(job_arg["ui"]["section"], "job", "{id}");
            assert_eq!(job_arg["conflicts_with"], serde_json::json!([]), "{id}");
        }
        assert_eq!(arg(&json, "job_status_file")["value"]["kind"], "path");
        assert_eq!(arg(&json, "validate_only")["value"]["kind"], "flag");
        let help = with_job_args(SampleCli::command()).render_long_help().to_string();
        assert!(!help.contains("job-status-file"));
        assert!(!help.contains("describe-json"));
    }

    #[test]
    fn check_spec_accepts_a_complete_table() {
        assert_eq!(check_spec(SampleCli::command(), &SAMPLE_SPEC), Vec::<String>::new());
    }

    #[test]
    fn check_spec_reports_missing_and_stale_entries() {
        const BROKEN: ToolSpec = ToolSpec {
            name: "sample_tool",
            resume_mode: ResumeMode::Flag,
            resume_args: &["resume"],
            args: &[
                ArgSpec::new("input").dangers(&[Danger::DeletesInput]),
                ArgSpec::new("count").conflicts_with(&["nothing"]),
                ArgSpec::new("all"),
                ArgSpec::new("all"),
                ArgSpec::new("mode"),
                ArgSpec::new("native"),
                ArgSpec::new("ratio"),
                ArgSpec::new("ids"),
                ArgSpec::new("gone"),
            ],
        };
        let problems = check_spec(SampleCli::command(), &BROKEN).join("\n");
        for expected in [
            "引数 options が表にありません",
            "表の id gone が clap の定義にありません",
            "表の id all が重複しています",
            "表の id count が参照する nothing が clap の定義にありません",
            "引数 input は gui を blocked にする必要があります",
            "引数 native の default_missing_vals が clap にあるのに表にありません",
            "引数 ratio の requires が clap にあるのに表にありません",
            "resume_args の resume が clap の定義にありません",
        ] {
            assert!(problems.contains(expected), "{expected}\n---\n{problems}");
        }
    }

    #[test]
    fn job_arguments_parse_next_to_the_tool_arguments() {
        let invocation = parse_job(&["tool", "--input", "a", "--job-stop-file", "stop"]).unwrap();
        assert_eq!(invocation.mode, Mode::Run);
        assert_eq!(invocation.cli.count, 3);
        assert!(!invocation.job.validate_only);
        assert_eq!(invocation.job.job_stop_file.as_deref(), Some(std::path::Path::new("stop")));
    }

    #[test]
    fn validate_only_returns_cli_when_arguments_parse() {
        let invocation = parse_job(&[
            "tool",
            "--input",
            "a",
            "--validate-only",
            "--job-status-file",
            "s.json",
        ])
        .unwrap();
        assert_eq!(invocation.mode, Mode::ValidateOnly);
        assert!(invocation.job.validate_only);
        assert_eq!(invocation.job.job_status_file.as_deref(), Some(std::path::Path::new("s.json")));
    }

    #[test]
    fn validate_only_turns_clap_errors_into_reports() {
        let report = parse_job(&["tool", "--validate-only", "--count", "x"]).err().unwrap();
        assert!(!report.ok);
        assert_eq!(report.exit_code(), 2);
        assert!(report.plan.is_none());
        assert_eq!(report.errors[0].code, ErrorCode::Parse);
        assert_eq!(report.errors[0].args, ["count"]);
        assert!(report.errors[0].message.contains("invalid value 'x'"));
        assert!(!report.errors[0].message.contains("Usage:"));
        assert!(!report.errors[0].message.contains("For more information"));

        let conflict = parse_job(&[
            "tool",
            "--validate-only",
            "--input",
            "a",
            "--count",
            "1",
            "--all",
        ])
        .err()
        .unwrap();
        assert_eq!(conflict.errors[0].code, ErrorCode::Parse);
        assert_eq!(conflict.errors[0].args.len(), 2);
        assert!(conflict.errors[0].args.contains(&"count".to_string()));
        assert!(conflict.errors[0].args.contains(&"all".to_string()));

        let missing = parse_job(&["tool", "--validate-only"]).err().unwrap();
        assert_eq!(missing.errors[0].args, ["input"]);
    }

    #[test]
    fn validate_only_with_help_or_version_is_an_error() {
        for flag in ["--help", "-h"] {
            let report = parse_job(&["tool", "--validate-only", flag]).err().unwrap();
            assert_eq!(report.errors[0].code, ErrorCode::Parse);
            assert!(report.errors[0].message.contains("--help"));
            assert!(report.plan.is_none());
        }
    }

    fn conflict_count(validation: &Validation, status: Option<&str>, stop: Option<&str>) -> usize {
        validation
            .job_path_conflicts(&JobArgs {
                job_status_file: status.map(PathBuf::from),
                job_stop_file: stop.map(PathBuf::from),
                ..JobArgs::default()
            })
            .len()
    }

    #[test]
    fn job_paths_must_not_hit_inputs_outputs_or_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.psv");
        std::fs::write(&input, b"x").unwrap();
        let output = dir.path().join("out.psv");
        let mut validation = Validation::new();
        validation.add_input(&input, None, None);
        validation.add_output(&output, OutputKind::File, OnExisting::Overwrite);
        let (input, output) = (input.to_str().unwrap(), output.to_str().unwrap());
        let other = dir.path().join("status.json");
        let other = other.to_str().unwrap();

        assert_eq!(conflict_count(&validation, Some(other), None), 0);
        assert_eq!(conflict_count(&validation, Some(input), None), 1);
        assert_eq!(conflict_count(&validation, Some(output), None), 1);
        assert_eq!(conflict_count(&validation, None, Some(input)), 1);
        assert_eq!(conflict_count(&validation, Some(other), Some(other)), 1);
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let alias = dir.path().join("sub").join("..").join("in.psv");
        assert_eq!(conflict_count(&validation, Some(alias.to_str().unwrap()), None), 1);
    }

    #[test]
    fn protected_places_cover_everything_below_them() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let model = dir.path().join("nn.bin");
        std::fs::write(&model, b"x").unwrap();
        let mut validation = Validation::new();
        validation.protect(&out);
        validation.protect(&model);
        validation.protect(&dir.path().join("later"));
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();

        assert_eq!(conflict_count(&validation, Some(&path("status.json")), None), 0);
        assert_eq!(conflict_count(&validation, Some(&path("out")), None), 1);
        assert_eq!(conflict_count(&validation, Some(&path("out/a.psv.done")), None), 1);
        assert_eq!(conflict_count(&validation, None, Some(&path("out/sub/stop"))), 1);
        assert_eq!(conflict_count(&validation, Some(&path("nn.bin")), None), 1);
        assert_eq!(conflict_count(&validation, Some(&path("later/gensfen.jsonl")), None), 1);
        assert_eq!(conflict_count(&validation, Some(&path("out2")), None), 0);
        assert_eq!(conflict_count(&validation, Some(&path("out/../status.json")), None), 0);
    }

    #[test]
    fn start_job_refuses_protected_paths_even_when_validation_failed() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("teacher.psv");
        std::fs::write(&data, b"precious").unwrap();
        let mut validation = Validation::new();
        validation.protect(&data);
        let job = JobArgs {
            job_status_file: Some(data.clone()),
            ..JobArgs::default()
        };
        let prepared: Result<(), anyhow::Error> = Err(anyhow::anyhow!("invalid arguments"));
        let result = start_job(&SAMPLE_SPEC, &job, Mode::Run, validation, &prepared);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&data).unwrap(), b"precious");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn start_job_refuses_conflicting_paths_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.psv");
        std::fs::write(&input, b"precious").unwrap();
        let mut validation = Validation::new();
        validation.add_input(&input, None, None);
        let job = JobArgs {
            job_status_file: Some(input.clone()),
            ..JobArgs::default()
        };
        let prepared: Result<(), anyhow::Error> = Ok(());
        let result = start_job(&SAMPLE_SPEC, &job, Mode::Run, validation, &prepared);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&input).unwrap(), b"precious");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
