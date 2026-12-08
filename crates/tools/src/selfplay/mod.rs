pub mod adjudication;
pub mod backend;
pub mod cpu_affinity;
pub mod engine;
pub mod game;
pub mod nps_bench;
pub mod position;
pub mod time_control;
pub mod types;

pub use backend::{
    BackendSearchResult, GameEngines, MultiPvCandidate, NativeBackend, SearchBackend, SearchParams,
    UsiBackend, UsiEngines,
};
pub use engine::{EngineConfig, EngineProcess};
pub use game::{GameConfig, GameResult, MoveEvent, run_game};
pub use position::{
    ParsedPosition, build_position, describe_position, ensure_start_positions_within_max_moves,
    load_start_positions, parse_position_line, parse_sfen_only, plies_before_start,
};
pub use time_control::TimeControl;
pub use types::{
    EvalLog, GameOutcome, InfoCallback, InfoSnapshot, SearchOutcome, SearchRequest, TimeArgs,
    duration_to_millis, side_label,
};

pub use adjudication::{DrawRule, ResignRule};

/// tournament が出力する動的制御の変更履歴ファイル名。
pub const CONTROL_HISTORY_FILE_NAME: &str = "control_history.jsonl";

/// tournament が出力するエンジン起動ログのファイル名。
pub const ENGINE_INIT_FILE_NAME: &str = "engine_init.jsonl";
