//! clap の `Command` と補足の表から、引数定義の JSON を作る。

use std::any::TypeId;
use std::path::PathBuf;

use clap::{Arg, ArgAction, Command};
use serde::Serialize;

use super::spec::{
    ArgSpec, Danger, Gui, JOB_ARG_IDS, ResumeMode, Role, Section, ToolSpec, Unit, ValueRange,
    job_arg_spec,
};

/// 引数定義の JSON の形式の番号。
pub const DESCRIBE_SCHEMA: u32 = 1;

/// `--describe-json` が出す JSON。
#[derive(Debug, Serialize)]
pub struct ToolDescription {
    pub schema: u32,
    pub tool: String,
    pub package_version: &'static str,
    pub build: BuildInfo,
    pub capabilities: Capabilities,
    pub command: CommandDescription,
}

#[derive(Debug, Serialize)]
pub struct BuildInfo {
    pub commit: Option<&'static str>,
    pub features: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub validate_only: bool,
    pub job_status_file: bool,
    pub job_stop_file: bool,
    pub resume: ResumeDescription,
}

#[derive(Debug, Serialize)]
pub struct ResumeDescription {
    pub mode: ResumeMode,
    pub args: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct CommandDescription {
    pub name: String,
    pub about: Option<String>,
    pub long_about: Option<String>,
    pub args: Vec<ArgDescription>,
    pub subcommands: Vec<CommandDescription>,
    pub subcommand_required: bool,
}

#[derive(Debug, Serialize)]
pub struct ArgDescription {
    pub id: String,
    pub long: Option<String>,
    pub short: Option<String>,
    pub positional: bool,
    pub index: Option<usize>,
    pub help: Option<String>,
    pub long_help: Option<String>,
    pub value: ValueDescription,
    pub required: bool,
    pub default: Option<Vec<String>>,
    pub conflicts_with: Vec<String>,
    pub requires: Vec<String>,
    pub required_unless: Vec<String>,
    pub hidden: bool,
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
    pub ui: UiDescription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Flag,
    Bool,
    Int,
    Float,
    String,
    Path,
    Enum,
}

#[derive(Debug, Serialize)]
pub struct ValueDescription {
    pub kind: ValueKind,
    pub min_values: usize,
    pub max_values: Option<usize>,
    pub repeatable: bool,
    pub default_missing: Option<&'static str>,
    pub delimiter: Option<String>,
    pub possible_values: Vec<PossibleValueDescription>,
    pub range: Option<ValueRange>,
}

#[derive(Debug, Serialize)]
pub struct PossibleValueDescription {
    pub name: String,
    pub help: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UiDescription {
    pub role: Role,
    pub file_kinds: &'static [&'static str],
    pub format_hint: Option<&'static str>,
    pub unit: Option<Unit>,
    pub section: Section,
    pub dangers: &'static [Danger],
    pub gui: Gui,
}

fn build_features() -> Vec<&'static str> {
    let mut features = Vec::new();
    if cfg!(feature = "nnue-arch") {
        features.push("nnue-arch");
    }
    if cfg!(feature = "dlshogi-onnx") {
        features.push("dlshogi-onnx");
    }
    if cfg!(feature = "aobazero-onnx") {
        features.push("aobazero-onnx");
    }
    if cfg!(feature = "search-tree-sample") {
        features.push("search-tree-sample");
    }
    features
}

/// clap の `Command` と補足の表から引数定義を作る。
pub fn describe(command: Command, spec: &ToolSpec) -> ToolDescription {
    let mut command = super::with_job_args(command);
    command.build();
    let mut description = describe_command(&command, spec);
    // derive の既定の名前はパッケージ名なので、最上位は実行ファイルの名前に揃える。
    description.name = spec.name.to_string();
    ToolDescription {
        schema: DESCRIBE_SCHEMA,
        tool: spec.name.to_string(),
        package_version: env!("CARGO_PKG_VERSION"),
        build: BuildInfo {
            commit: option_env!("RSHOGI_BUILD_COMMIT"),
            features: build_features(),
        },
        capabilities: Capabilities {
            validate_only: true,
            job_status_file: true,
            job_stop_file: true,
            resume: ResumeDescription {
                mode: spec.resume_mode,
                args: spec.resume_args.to_vec(),
            },
        },
        command: description,
    }
}

fn is_builtin(arg: &Arg) -> bool {
    matches!(
        arg.get_action(),
        ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
    )
}

/// 定義に載せる引数 (`--help`・`--version` を除く) を定義順に返す。
pub(super) fn described_arguments(command: &Command) -> impl Iterator<Item = &Arg> {
    command.get_arguments().filter(|arg| !is_builtin(arg))
}

/// 排他は片側にだけ宣言されていることが多いので、両側から引けるようにそろえる。
fn make_conflicts_symmetric(args: &mut [ArgDescription]) {
    let pairs: Vec<(String, String)> = args
        .iter()
        .flat_map(|arg| arg.conflicts_with.iter().map(|other| (other.clone(), arg.id.clone())))
        .collect();
    for (id, other) in pairs {
        if let Some(arg) = args.iter_mut().find(|arg| arg.id == id) {
            push_unique(&mut arg.conflicts_with, &other);
        }
    }
}

fn describe_command(command: &Command, spec: &ToolSpec) -> CommandDescription {
    let mut args: Vec<ArgDescription> = described_arguments(command)
        .map(|arg| describe_arg(command, arg, spec))
        .collect();
    make_conflicts_symmetric(&mut args);
    CommandDescription {
        name: command.get_name().to_string(),
        about: command.get_about().map(ToString::to_string),
        long_about: command.get_long_about().map(ToString::to_string),
        args,
        subcommands: command
            .get_subcommands()
            .filter(|sub| sub.get_name() != "help")
            .map(|sub| describe_command(sub, spec))
            .collect(),
        subcommand_required: command.is_subcommand_required_set(),
    }
}

fn value_kind(arg: &Arg) -> ValueKind {
    if !arg.get_action().takes_values() {
        return ValueKind::Flag;
    }
    let ty = arg.get_value_parser().type_id();
    let is = |id: TypeId| ty == id;
    if is(TypeId::of::<bool>()) {
        ValueKind::Bool
    } else if [
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
        TypeId::of::<i8>(),
        TypeId::of::<i16>(),
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
        TypeId::of::<isize>(),
    ]
    .into_iter()
    .any(is)
    {
        ValueKind::Int
    } else if is(TypeId::of::<f32>()) || is(TypeId::of::<f64>()) {
        ValueKind::Float
    } else if is(TypeId::of::<PathBuf>()) {
        ValueKind::Path
    } else if !arg.get_possible_values().is_empty() {
        ValueKind::Enum
    } else {
        ValueKind::String
    }
}

fn is_unsigned(arg: &Arg) -> bool {
    let ty = arg.get_value_parser().type_id();
    [
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
    ]
    .into_iter()
    .any(|id| ty == id)
}

fn push_unique(ids: &mut Vec<String>, id: &str) {
    if !ids.iter().any(|existing| existing == id) {
        ids.push(id.to_string());
    }
}

fn describe_arg(command: &Command, arg: &Arg, spec: &ToolSpec) -> ArgDescription {
    let id = arg.get_id().as_str();
    let is_job_arg = JOB_ARG_IDS.contains(&id);
    let fallback = ArgSpec::new("");
    let job_spec;
    let arg_spec = if is_job_arg {
        job_spec = job_arg_spec("");
        &job_spec
    } else {
        spec.find(id).unwrap_or(&fallback)
    };

    let kind = value_kind(arg);
    let (min_values, max_values) = if kind == ValueKind::Flag {
        (0, Some(0))
    } else {
        let range = arg.get_num_args().unwrap_or_else(|| 1.into());
        let max = range.max_values();
        (range.min_values(), (max != usize::MAX).then_some(max))
    };
    let default: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();

    let mut conflicts_with = Vec::new();
    for other in command.get_arg_conflicts_with(arg) {
        push_unique(&mut conflicts_with, other.get_id().as_str());
    }
    for other in arg_spec.conflicts_with {
        push_unique(&mut conflicts_with, other);
    }

    ArgDescription {
        id: id.to_string(),
        long: arg.get_long().map(str::to_string),
        short: arg.get_short().map(String::from),
        positional: arg.is_positional(),
        index: arg.get_index(),
        help: arg.get_help().map(ToString::to_string),
        long_help: arg.get_long_help().map(ToString::to_string),
        value: ValueDescription {
            kind,
            min_values,
            max_values,
            repeatable: matches!(arg.get_action(), ArgAction::Append | ArgAction::Count),
            default_missing: arg_spec.default_missing,
            delimiter: arg.get_value_delimiter().map(String::from),
            possible_values: if kind == ValueKind::Enum {
                arg.get_possible_values()
                    .iter()
                    .filter(|value| !value.is_hide_set())
                    .map(|value| PossibleValueDescription {
                        name: value.get_name().to_string(),
                        help: value.get_help().map(ToString::to_string),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            range: arg_spec.range.or_else(|| {
                (kind == ValueKind::Int && is_unsigned(arg)).then_some(ValueRange {
                    min: Some(0.0),
                    max: None,
                })
            }),
        },
        required: arg.is_required_set(),
        // 値を取らない引数に clap が内部で持たせる "false" は既定値として見せない。
        default: (kind != ValueKind::Flag && !default.is_empty()).then_some(default),
        conflicts_with,
        requires: arg_spec.requires.iter().map(ToString::to_string).collect(),
        required_unless: arg_spec.required_unless.iter().map(ToString::to_string).collect(),
        hidden: arg.is_hide_set(),
        available: arg_spec.unavailable_reason.is_none(),
        unavailable_reason: arg_spec.unavailable_reason,
        ui: UiDescription {
            role: arg_spec.role,
            file_kinds: arg_spec.file_kinds,
            format_hint: arg_spec.format_hint,
            unit: arg_spec.unit,
            section: arg_spec.section,
            dangers: arg_spec.dangers,
            gui: arg_spec.gui,
        },
    }
}

/// 補足の表と clap の定義の食い違いを列挙する。空なら一致している。
///
/// 各ツールの試験から呼び、表への載せ忘れと、clap に無い id の書き残しを落とす。
pub fn check_spec(command: Command, spec: &ToolSpec) -> Vec<String> {
    let mut command = super::with_job_args(command);
    command.build();
    let mut problems = Vec::new();
    if command.get_subcommands().any(|sub| sub.get_name() != "help") {
        problems.push("サブコマンドを持つツールの表には対応していません".to_string());
    }
    let clap_ids: Vec<&str> =
        described_arguments(&command).map(|arg| arg.get_id().as_str()).collect();

    for id in JOB_ARG_IDS {
        if !clap_ids.contains(&id) {
            problems.push(format!("ジョブ用の引数 {id} が clap の定義にありません"));
        }
    }
    for arg in described_arguments(&command) {
        let id = arg.get_id().as_str();
        if JOB_ARG_IDS.contains(&id) {
            continue;
        }
        let Some(arg_spec) = spec.find(id) else {
            problems.push(format!("引数 {id} が表にありません"));
            continue;
        };
        // clap は requires・required_unless・default_missing_value を読み出す公開 API を
        // 持たないので、Debug 出力で「clap に関係があるのに表が空」だけを見分ける。
        let debug = format!("{arg:?}");
        for (field, declared) in [
            ("requires", !arg_spec.requires.is_empty()),
            ("r_unless", !arg_spec.required_unless.is_empty()),
            (
                "default_missing_vals",
                // 値を取らない引数は clap が内部で "true" を持たせる。
                arg_spec.default_missing.is_some() || !arg.get_action().takes_values(),
            ),
        ] {
            if !debug.contains(&format!("{field}: ")) {
                problems.push(format!("clap の Debug 出力に {field} がありません"));
            } else if !debug.contains(&format!("{field}: []")) && !declared {
                problems.push(format!("引数 {id} の {field} が clap にあるのに表にありません"));
            }
        }
        if arg_spec.gui != Gui::Blocked
            && (arg_spec.role == Role::EngineArgs
                || arg_spec.dangers.iter().any(|danger| danger.requires_blocked_gui()))
        {
            problems.push(format!("引数 {id} は gui を blocked にする必要があります"));
        }
    }
    for (index, arg_spec) in spec.args.iter().enumerate() {
        if !clap_ids.contains(&arg_spec.id) || JOB_ARG_IDS.contains(&arg_spec.id) {
            problems.push(format!("表の id {} が clap の定義にありません", arg_spec.id));
        }
        if spec.args[..index].iter().any(|earlier| earlier.id == arg_spec.id) {
            problems.push(format!("表の id {} が重複しています", arg_spec.id));
        }
        for related in arg_spec
            .conflicts_with
            .iter()
            .chain(arg_spec.requires)
            .chain(arg_spec.required_unless)
        {
            if !clap_ids.contains(related) {
                problems.push(format!(
                    "表の id {} が参照する {related} が clap の定義にありません",
                    arg_spec.id
                ));
            }
        }
    }
    for id in spec.resume_args {
        if !clap_ids.contains(id) {
            problems.push(format!("resume_args の {id} が clap の定義にありません"));
        }
    }
    problems
}
