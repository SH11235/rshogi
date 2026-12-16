//! 引数だけの検証 (`--validate-only`) の結果の組み立て。
//!
//! 各ツールの検証関数は `Result` を返し、最初のエラーで止まる。通常の実行はその `Err` を
//! そのまま返し、`--validate-only` は同じ `Err` を JSON にする。

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::JobArgs;

/// 検証の結果の JSON の形式の番号。
pub const VALIDATION_SCHEMA: u32 = 1;

/// `plan.inputs` に載せる件数の上限。
pub const MAX_PLAN_INPUTS: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// clap の解釈の失敗。
    Parse,
    Conflict,
    Missing,
    InvalidValue,
    InputNotFound,
    OutputConflict,
    Unavailable,
    Other,
}

/// エラーか警告の 1 件。`args` は関係する引数の id。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue<C> {
    pub code: C,
    pub args: Vec<String>,
    pub message: String,
}

/// 実行して初めて分かる検査。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeferredCheck {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlanInput {
    pub path: String,
    pub bytes: Option<u64>,
    pub records: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    File,
    Dir,
    Prefix,
}

/// 出力先がもうあるときの動き。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnExisting {
    Overwrite,
    Refuse,
    Resume,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlanOutput {
    pub path: String,
    pub kind: OutputKind,
    pub exists: bool,
    pub on_existing: OnExisting,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub inputs: Vec<PlanInput>,
    pub inputs_truncated: bool,
    pub outputs: Vec<PlanOutput>,
    pub temp_dirs: Vec<String>,
    pub estimated_memory_bytes: Option<u64>,
    pub estimated_output_bytes: Option<u64>,
    pub estimated_temp_bytes: Option<u64>,
}

/// `--validate-only` が出す JSON。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ValidationReport {
    pub schema: u32,
    pub ok: bool,
    pub errors: Vec<Issue<ErrorCode>>,
    pub warnings: Vec<Issue<String>>,
    pub deferred_checks: Vec<DeferredCheck>,
    pub plan: Option<Plan>,
}

impl ValidationReport {
    /// clap の解釈に失敗したときの結果。
    pub fn parse_failure(args: Vec<String>, message: String) -> Self {
        Self {
            schema: VALIDATION_SCHEMA,
            ok: false,
            errors: vec![Issue {
                code: ErrorCode::Parse,
                args,
                message,
            }],
            warnings: Vec::new(),
            deferred_checks: Vec::new(),
            plan: None,
        }
    }

    /// 呼び出し側が見る終了コード。
    pub fn exit_code(&self) -> i32 {
        if self.ok { 0 } else { 2 }
    }
}

/// 存在する所までを実体に解決したパス。別名 (相対パス・`..`・symlink) を同じ場所として比べる。
fn resolved_location(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut missing = Vec::new();
    let mut existing = absolute.as_path();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return missing.iter().rev().fold(canonical, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

fn same_location(a: &Path, b: &Path) -> bool {
    resolved_location(a) == resolved_location(b)
}

fn ids(args: &[&str]) -> Vec<String> {
    args.iter().map(ToString::to_string).collect()
}

struct RawInput {
    path: PathBuf,
    bytes: Option<u64>,
    records: Option<u64>,
}

struct RawOutput {
    path: PathBuf,
    kind: OutputKind,
    exists: bool,
    on_existing: OnExisting,
}

/// 検証の途中で集める情報。検証関数に `&mut` で渡す。
#[derive(Default)]
pub struct Validation {
    blame: Option<(ErrorCode, Vec<String>)>,
    strict_errors: Vec<Issue<ErrorCode>>,
    warnings: Vec<Issue<String>>,
    deferred_checks: Vec<DeferredCheck>,
    inputs: Vec<RawInput>,
    input_count: usize,
    /// `inputs` の上限を超えて載せなかった入力のうち、UTF-8 で表せないパス。
    unlisted_non_utf8_inputs: Vec<PathBuf>,
    /// 載せなかった分も含めた入力のパス。状態ファイルとの重なりを見るのに使う。
    input_paths: Vec<PathBuf>,
    outputs: Vec<RawOutput>,
    temp_dirs: Vec<PathBuf>,
    /// plan には載せないが、状態ファイル・停止要求ファイルを置かせない場所。
    protected: Vec<PathBuf>,
    estimated_memory_bytes: Option<u64>,
    estimated_output_bytes: Option<u64>,
    estimated_temp_bytes: Option<u64>,
}

impl Validation {
    pub fn new() -> Self {
        Self::default()
    }

    /// 直後に返すエラーの種類と、関係する引数の id を記録する。
    ///
    /// エラーの値そのものには触れないので、通常の実行が出す文面は変わらない。
    pub fn blame(&mut self, code: ErrorCode, args: &[&str]) {
        self.blame = Some((code, ids(args)));
    }

    /// `result` が `Err` のときだけ [`Self::blame`] と同じ記録をする。
    pub fn tagged<T, E>(
        &mut self,
        code: ErrorCode,
        args: &[&str],
        result: Result<T, E>,
    ) -> Result<T, E> {
        if result.is_err() {
            self.blame(code, args);
        }
        result
    }

    /// `--validate-only` のときだけエラーにする検査。通常の実行は止めない。
    pub fn strict_error(&mut self, code: ErrorCode, args: &[&str], message: impl Into<String>) {
        self.strict_errors.push(Issue {
            code,
            args: ids(args),
            message: message.into(),
        });
    }

    pub fn warn(&mut self, code: &str, args: &[&str], message: impl Into<String>) {
        self.warnings.push(Issue {
            code: code.to_string(),
            args: ids(args),
            message: message.into(),
        });
    }

    pub fn defer(&mut self, code: &str, message: impl Into<String>) {
        self.deferred_checks.push(DeferredCheck {
            code: code.to_string(),
            message: message.into(),
        });
    }

    /// 展開した後の入力を 1 件足す。上限を超えた分は数だけ数える。
    pub fn add_input(&mut self, path: &Path, bytes: Option<u64>, records: Option<u64>) {
        self.input_count += 1;
        self.input_paths.push(path.to_path_buf());
        if self.inputs.len() >= MAX_PLAN_INPUTS && path.to_str().is_none() {
            self.unlisted_non_utf8_inputs.push(path.to_path_buf());
        }
        if self.inputs.len() < MAX_PLAN_INPUTS {
            self.inputs.push(RawInput {
                path: path.to_path_buf(),
                bytes,
                records,
            });
        }
    }

    /// 実行すると書く・置き換える先を 1 件足す。今あるかどうかはここで調べる。
    pub fn add_output(&mut self, path: &Path, kind: OutputKind, on_existing: OnExisting) {
        let exists = match kind {
            OutputKind::Prefix => false,
            OutputKind::File | OutputKind::Dir => path.symlink_metadata().is_ok(),
        };
        self.outputs.push(RawOutput {
            path: path.to_path_buf(),
            kind,
            exists,
            on_existing,
        });
    }

    /// 分割の出力など、同じ prefix を持つ出力の組を 1 件として足す。
    ///
    /// `exists` は、その組のファイルがもう 1 つでもあるか。
    pub fn add_prefix_output(&mut self, prefix: &Path, exists: bool, on_existing: OnExisting) {
        self.outputs.push(RawOutput {
            path: prefix.to_path_buf(),
            kind: OutputKind::Prefix,
            exists,
            on_existing,
        });
    }

    pub fn add_temp_dir(&mut self, path: &Path) {
        self.temp_dirs.push(path.to_path_buf());
    }

    /// 状態ファイル・停止要求ファイルを置かせない場所を足す。`path` 自身と、その配下の全部を守る。
    ///
    /// plan には載らない。検証関数がエラーで戻っても守りたい場所 (引数に書かれた入力・
    /// モデル・出力先) を、検証の前に足しておくのに使う。
    pub fn protect(&mut self, path: &Path) {
        self.protected.push(path.to_path_buf());
    }

    pub fn set_estimated_memory_bytes(&mut self, bytes: u64) {
        self.estimated_memory_bytes = Some(bytes);
    }

    pub fn set_estimated_output_bytes(&mut self, bytes: u64) {
        self.estimated_output_bytes = Some(bytes);
    }

    pub fn set_estimated_temp_bytes(&mut self, bytes: u64) {
        self.estimated_temp_bytes = Some(bytes);
    }

    /// 状態ファイル・停止要求ファイルのパスが、入力・出力先・一時ディレクトリや互いと
    /// 重なっていれば、その説明を返す。
    pub(super) fn job_path_conflicts(&self, job: &JobArgs) -> Vec<String> {
        let mut messages = Vec::new();
        let status = job.job_status_file.as_deref();
        let stop = job.job_stop_file.as_deref();
        if let (Some(status), Some(stop)) = (status, stop)
            && same_location(status, stop)
        {
            messages.push(format!(
                "--job-status-file and --job-stop-file point to the same path: {}",
                status.display()
            ));
        }
        let protected = self
            .input_paths
            .iter()
            .chain(self.outputs.iter().map(|output| &output.path))
            .chain(&self.temp_dirs);
        for path in protected {
            for (flag, job_path) in [("--job-status-file", status), ("--job-stop-file", stop)] {
                if job_path.is_some_and(|job_path| same_location(job_path, path)) {
                    messages.push(format!(
                        "{flag} points to an input or output of this run: {}",
                        path.display()
                    ));
                }
            }
        }
        for path in &self.protected {
            let root = resolved_location(path);
            for (flag, job_path) in [("--job-status-file", status), ("--job-stop-file", stop)] {
                if job_path.is_some_and(|job_path| resolved_location(job_path).starts_with(&root)) {
                    messages.push(format!(
                        "{flag} points to or into an input or output of this run: {}",
                        path.display()
                    ));
                }
            }
        }
        messages
    }

    /// 検証関数の結果と合わせて、出力する JSON を作る。
    pub fn into_report(self, error: Option<&anyhow::Error>) -> ValidationReport {
        self.into_report_with_message(error.map(|error| format!("{error:#}")))
    }

    /// [`Self::into_report`] の、エラーを文で受け取る形。`anyhow` 以外のエラー型のツールが使う。
    pub fn into_report_with_message(mut self, error: Option<String>) -> ValidationReport {
        let mut errors = Vec::new();
        if let Some(message) = error {
            let (code, args) = self.blame.take().unwrap_or((ErrorCode::Other, Vec::new()));
            errors.push(Issue {
                code,
                args,
                message,
            });
        }
        errors.append(&mut self.strict_errors);
        for path in &self.unlisted_non_utf8_inputs {
            errors.push(Issue {
                code: ErrorCode::InvalidValue,
                args: Vec::new(),
                message: format!("UTF-8 で表せないパスは扱えません: {}", path.to_string_lossy()),
            });
        }

        let mut path_string = |path: &Path| -> String {
            let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            match absolute.to_str() {
                Some(text) => text.to_string(),
                None => {
                    let lossy = absolute.to_string_lossy().into_owned();
                    errors.push(Issue {
                        code: ErrorCode::InvalidValue,
                        args: Vec::new(),
                        message: format!("UTF-8 で表せないパスは扱えません: {lossy}"),
                    });
                    lossy
                }
            }
        };
        let plan = Plan {
            inputs: self
                .inputs
                .iter()
                .map(|input| PlanInput {
                    path: path_string(&input.path),
                    bytes: input.bytes,
                    records: input.records,
                })
                .collect(),
            inputs_truncated: self.input_count > self.inputs.len(),
            outputs: self
                .outputs
                .iter()
                .map(|output| PlanOutput {
                    path: path_string(&output.path),
                    kind: output.kind,
                    exists: output.exists,
                    on_existing: output.on_existing,
                })
                .collect(),
            temp_dirs: self.temp_dirs.iter().map(|dir| path_string(dir)).collect(),
            estimated_memory_bytes: self.estimated_memory_bytes,
            estimated_output_bytes: self.estimated_output_bytes,
            estimated_temp_bytes: self.estimated_temp_bytes,
        };

        ValidationReport {
            schema: VALIDATION_SCHEMA,
            ok: errors.is_empty(),
            errors,
            warnings: self.warnings,
            deferred_checks: self.deferred_checks,
            plan: Some(plan),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_error_carries_blame_and_full_message() {
        let mut validation = Validation::new();
        validation.blame(ErrorCode::Conflict, &["single_game", "games"]);
        let error = anyhow::anyhow!("inner").context("outer");
        let report = validation.into_report(Some(&error));
        assert!(!report.ok);
        assert_eq!(report.exit_code(), 2);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].code, ErrorCode::Conflict);
        assert_eq!(report.errors[0].args, ["single_game", "games"]);
        assert_eq!(report.errors[0].message, "outer: inner");
        assert!(report.plan.is_some());
    }

    #[test]
    fn prefix_output_keeps_the_given_existence() {
        let mut validation = Validation::new();
        validation.add_prefix_output(Path::new("out/train"), true, OnExisting::Overwrite);
        let report = validation.into_report_with_message(Some("io".to_string()));
        assert_eq!(report.errors[0].message, "io");
        let output = &report.plan.unwrap().outputs[0];
        assert_eq!(output.kind, OutputKind::Prefix);
        assert!(output.exists);
    }

    #[test]
    fn untagged_error_is_other_without_args() {
        let error = anyhow::anyhow!("boom");
        let report = Validation::new().into_report(Some(&error));
        assert_eq!(report.errors[0].code, ErrorCode::Other);
        assert!(report.errors[0].args.is_empty());
    }

    #[test]
    fn tagged_records_only_on_error() {
        let mut validation = Validation::new();
        let ok: Result<u8, anyhow::Error> = validation.tagged(ErrorCode::Missing, &["a"], Ok(1));
        assert!(ok.is_ok());
        let report = validation.into_report(Some(&anyhow::anyhow!("later")));
        assert_eq!(report.errors[0].code, ErrorCode::Other);
    }

    #[test]
    fn strict_errors_fail_validation_without_run_error() {
        let mut validation = Validation::new();
        validation.strict_error(ErrorCode::InputNotFound, &["input"], "入力が 0 件です");
        let report = validation.into_report(None);
        assert!(!report.ok);
        assert_eq!(report.errors[0].code, ErrorCode::InputNotFound);
    }

    #[test]
    fn clean_validation_is_ok_with_all_keys() {
        let mut validation = Validation::new();
        validation.warn("memory", &["chunk_size"], "w");
        validation.defer("nnue_format", "d");
        let report = validation.into_report(None);
        assert!(report.ok);
        assert_eq!(report.exit_code(), 0);
        let json = serde_json::to_value(&report).unwrap();
        for key in [
            "schema",
            "ok",
            "errors",
            "warnings",
            "deferred_checks",
            "plan",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
        let plan = &json["plan"];
        for key in [
            "inputs",
            "inputs_truncated",
            "outputs",
            "temp_dirs",
            "estimated_memory_bytes",
            "estimated_output_bytes",
            "estimated_temp_bytes",
        ] {
            assert!(plan.get(key).is_some(), "{key}");
        }
        assert!(plan["estimated_memory_bytes"].is_null());
        assert_eq!(json["warnings"][0]["code"], "memory");
        assert_eq!(json["deferred_checks"][0]["code"], "nnue_format");
    }

    #[test]
    fn inputs_are_truncated_and_paths_are_absolute() {
        let mut validation = Validation::new();
        for index in 0..MAX_PLAN_INPUTS + 5 {
            validation.add_input(Path::new(&format!("in{index}.psv")), Some(40), Some(1));
        }
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("out.psv");
        std::fs::write(&existing, b"x").unwrap();
        validation.add_output(&existing, OutputKind::File, OnExisting::Overwrite);
        validation.add_output(&dir.path().join("new"), OutputKind::Dir, OnExisting::Refuse);
        let plan = validation.into_report(None).plan.unwrap();
        assert_eq!(plan.inputs.len(), MAX_PLAN_INPUTS);
        assert!(plan.inputs_truncated);
        assert!(Path::new(&plan.inputs[0].path).is_absolute());
        assert!(plan.outputs[0].exists);
        assert!(!plan.outputs[1].exists);
        let json = serde_json::to_value(&plan.outputs[0]).unwrap();
        assert_eq!(json["kind"], "file");
        assert_eq!(json["on_existing"], "overwrite");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_is_reported_as_error() {
        use std::os::unix::ffi::OsStrExt;
        let mut validation = Validation::new();
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff.psv"));
        validation.add_input(path, None, None);
        let report = validation.into_report(None);
        assert!(!report.ok);
        assert_eq!(report.errors[0].code, ErrorCode::InvalidValue);
    }
}
