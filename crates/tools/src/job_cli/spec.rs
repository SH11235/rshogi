//! clap の定義から取れない引数の意味を、ツールごとに宣言する表。

use serde::Serialize;

/// 引数の役割。呼び出し側がファイル選択や argv の組み立てを決めるのに使う。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Plain,
    InputFile,
    InputDir,
    /// ファイルかディレクトリ。
    InputPath,
    /// ツールが自前でカンマ区切り・glob を解く 1 つの文字列。
    InputList,
    OutputFile,
    OutputDir,
    OutputPrefix,
    TempDir,
    EngineExecutable,
    EngineArgs,
    NnueFile,
    ProgressCoeffFile,
    StartposFile,
    ParamsFile,
    OnnxModel,
    /// `Name=Value`。
    UsiOption,
    /// `INDEX:Name=Value`。
    IndexedUsiOption,
    /// `INDEX:PATH`。
    IndexedPath,
    /// `INDEX:VALUE`。
    IndexedValue,
}

/// 値の単位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Records,
    Bytes,
    Mib,
    Ms,
    Games,
    Nodes,
    Threads,
    Plies,
    Cp,
}

/// 画面で引数をまとめる区分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Basic,
    Io,
    Engine,
    Time,
    Search,
    Output,
    Advanced,
    Job,
}

/// 引数を指定したときに起きる、取り消せない操作や資源の使い方。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Danger {
    DeletesInput,
    DeletesRecoveryData,
    OverwritesOutput,
    TruncatesOutput,
    RemovesLock,
    SkipsMemoryCheck,
    MemoryGrowsWithInput,
    LoadsAllIntoMemory,
}

impl Danger {
    /// 画面から指定させない操作か。
    pub const fn requires_blocked_gui(self) -> bool {
        matches!(
            self,
            Self::DeletesInput
                | Self::DeletesRecoveryData
                | Self::RemovesLock
                | Self::SkipsMemoryCheck
        )
    }
}

/// 画面からの指定を許すか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gui {
    Allowed,
    /// 画面からは指定させない。コマンドラインでは使える。
    Blocked,
    /// 呼び出し側のプログラムが自分で付ける。
    Internal,
}

/// 途中で止まった実行の続け方。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeMode {
    None,
    /// `resume_args` の引数を足して同じ出力先で実行すると続きから動く。
    Flag,
    /// 同じ引数でもう一度実行すると、済んだ分を飛ばす。
    Rerun,
}

/// 値の範囲。`None` の側は制限なし。
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ValueRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// 引数 1 つ分の補足。
#[derive(Clone, Copy, Debug)]
pub struct ArgSpec {
    /// clap の id。
    pub id: &'static str,
    pub role: Role,
    pub file_kinds: &'static [&'static str],
    pub format_hint: Option<&'static str>,
    pub unit: Option<Unit>,
    pub section: Section,
    pub dangers: &'static [Danger],
    pub gui: Gui,
    /// clap の定義に無い排他 (実行時の検査で見ているもの)。
    pub conflicts_with: &'static [&'static str],
    pub requires: &'static [&'static str],
    /// ここに挙げたどれかがあれば、この引数は無くてよい。
    pub required_unless: &'static [&'static str],
    /// 値を省いて書いたときの値。
    pub default_missing: Option<&'static str>,
    pub range: Option<ValueRange>,
    /// この build で使えない理由。使えるなら `None`。
    pub unavailable_reason: Option<&'static str>,
}

impl ArgSpec {
    /// 既定の補足 (`plain`・`advanced`・危険なし・画面から指定可)。
    pub const fn new(id: &'static str) -> Self {
        Self {
            id,
            role: Role::Plain,
            file_kinds: &[],
            format_hint: None,
            unit: None,
            section: Section::Advanced,
            dangers: &[],
            gui: Gui::Allowed,
            conflicts_with: &[],
            requires: &[],
            required_unless: &[],
            default_missing: None,
            range: None,
            unavailable_reason: None,
        }
    }

    pub const fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    pub const fn file_kinds(mut self, kinds: &'static [&'static str]) -> Self {
        self.file_kinds = kinds;
        self
    }

    pub const fn format_hint(mut self, hint: &'static str) -> Self {
        self.format_hint = Some(hint);
        self
    }

    pub const fn unit(mut self, unit: Unit) -> Self {
        self.unit = Some(unit);
        self
    }

    pub const fn section(mut self, section: Section) -> Self {
        self.section = section;
        self
    }

    pub const fn dangers(mut self, dangers: &'static [Danger]) -> Self {
        self.dangers = dangers;
        self
    }

    pub const fn gui(mut self, gui: Gui) -> Self {
        self.gui = gui;
        self
    }

    pub const fn conflicts_with(mut self, ids: &'static [&'static str]) -> Self {
        self.conflicts_with = ids;
        self
    }

    pub const fn requires(mut self, ids: &'static [&'static str]) -> Self {
        self.requires = ids;
        self
    }

    pub const fn required_unless(mut self, ids: &'static [&'static str]) -> Self {
        self.required_unless = ids;
        self
    }

    pub const fn default_missing(mut self, value: &'static str) -> Self {
        self.default_missing = Some(value);
        self
    }

    pub const fn range(mut self, min: Option<f64>, max: Option<f64>) -> Self {
        self.range = Some(ValueRange { min, max });
        self
    }

    pub const fn unavailable(mut self, reason: Option<&'static str>) -> Self {
        self.unavailable_reason = reason;
        self
    }
}

/// ツール 1 本分の補足。
#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    /// 実行ファイルの名前 (拡張子なし)。
    pub name: &'static str,
    pub resume_mode: ResumeMode,
    /// `resume_mode` が `Flag` のときに足す引数の id。
    pub resume_args: &'static [&'static str],
    /// `ArgSpec` の並び。ジョブ用の 4 つの引数は含めない。
    pub args: &'static [ArgSpec],
}

impl ToolSpec {
    pub(super) fn find(&self, id: &str) -> Option<&ArgSpec> {
        self.args.iter().find(|arg| arg.id == id)
    }
}

pub(super) const JOB_ARG_IDS: [&str; 4] = [
    "describe_json",
    "validate_only",
    "job_status_file",
    "job_stop_file",
];

pub(super) const fn job_arg_spec(id: &'static str) -> ArgSpec {
    ArgSpec::new(id).section(Section::Job).gui(Gui::Internal)
}
