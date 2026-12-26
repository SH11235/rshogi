//! gensfen が、feature 統合で universal edition が有効な構成でも静的 net を読み、
//! net が指定する bucket を選ぶことを確認する。

use std::process::{Command, Output};

use rshogi_core::nnue::HALFKA_HM_DIMENSIONS;
use rshogi_core::nnue::net_delta::test_utils::build_synthetic_layer_stacks;
use tempfile::{TempDir, tempdir};

/// 静的 LS net を読めなかったことを示すエラー文字列。
const STATIC_LOAD_FAILURE_MARKERS: [&str; 3] = [
    "静的 LayerStacks NNUE を読み込めません",
    "LayerStacks NNUE のみ対応",
    "Expected LayerStacks network",
];

/// 合成 net を持つ fixture。
struct Fixture {
    /// 合成 net を置く一時 dir。drop で削除される。
    temp: TempDir,
}

impl Fixture {
    fn with_routing(buckets: usize, spec: &str) -> Self {
        let fixture = Self {
            temp: tempdir().expect("tempdir"),
        };
        let mut synthetic = build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            HALFKA_HM_DIMENSIONS,
            1536,
            16,
            32,
            buckets,
        );
        let len = u32::from_le_bytes(synthetic.bytes[8..12].try_into().unwrap()) as usize;
        let mut arch = String::from_utf8(synthetic.bytes[12..12 + len].to_vec()).unwrap();
        arch.push_str(",ls_bucket=");
        arch.push_str(spec);
        synthetic
            .bytes
            .splice(8..12 + len, (arch.len() as u32).to_le_bytes().into_iter().chain(arch.bytes()));
        std::fs::write(fixture.net(), &synthetic.bytes).expect("write synthetic net");
        fixture
    }

    fn file(&self, name: &str) -> String {
        let path = self.temp.path().join(name);
        path.to_str().expect("temp path is valid UTF-8").to_string()
    }

    fn net(&self) -> String {
        self.file("synthetic_ls.bin")
    }
}

#[test]
fn gensfen_native_uses_net_bucket_spec() {
    let fixture = Fixture::with_routing(4, "ownking:2+oppking:2");
    let net = fixture.net();
    let starts = fixture.file("sfens.txt");
    let out_dir = fixture.file("gensfen");
    std::fs::write(
        &starts,
        "sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPKPPPP/1B5R1/LNSG1GSNL b - 1\n",
    )
    .unwrap();
    let binary = env!("CARGO_BIN_EXE_gensfen");
    let args = [
        "--eval-file",
        &net,
        "--out-dir",
        &out_dir,
        "--startpos-file",
        &starts,
        "--startpos-no-repeat=false",
        "--games",
        "2",
        "--concurrency",
        "2",
        "--max-moves",
        "2",
        "--depth",
        "2",
        "--hash-mb",
        "1",
        "--dedup-hash-size",
        "0",
    ];
    #[cfg(feature = "search-tree-sample")]
    let sample_path = std::path::Path::new(&out_dir).join("samples.psv");
    #[cfg(feature = "search-tree-sample")]
    let args = [
        args.as_slice(),
        &[
            "--tree-sample-p",
            "1",
            "--tree-sample-out",
            sample_path.to_str().unwrap(),
        ],
    ]
    .concat();
    let output = run(binary, &args);
    assert_static_layer_stacks_success(binary, &output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("mode=spec stored_buckets=4 routing_buckets=4"), "{stderr}");
    let mut games_counted = 0;
    for worker in 0..2 {
        let prefix = format!("worker {worker}: spec bucket distribution: ");
        let counts = stderr
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("{stderr}"));
        let (counts, _) = counts.split_once(" (used ").unwrap();
        let counts: [u64; 4] = serde_json::from_str(counts).unwrap();
        assert_eq!(counts, [0, counts[1], counts[1], 0], "{stderr}");
        games_counted += counts[1];
    }
    assert_eq!(games_counted, 2, "{stderr}");
    #[cfg(feature = "search-tree-sample")]
    assert!(std::fs::metadata(sample_path).unwrap().len() > 0);
}

/// `NNUE_ARCHITECTURE` は現状 USI option (process 内 global) で環境変数からは読まないため
/// tools 内では常に `Auto` だが、override が LayerStacks 系以外だと静的読み込みは
/// 正しく reject される。子プロセスが環境に左右されないよう明示的に除去して起動する。
fn run(binary: &str, args: &[&str]) -> Output {
    Command::new(binary)
        .args(args)
        .env_remove("NNUE_ARCHITECTURE")
        .output()
        .expect("run command")
}

/// exit 0 かつ「静的 LS net を読めなかった」痕跡がないことを確認する。
fn assert_static_layer_stacks_success(label: &str, output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{label}: status={}\nstdout={stdout}\nstderr={stderr}",
        output.status
    );
    for marker in STATIC_LOAD_FAILURE_MARKERS {
        assert!(
            !stdout.contains(marker) && !stderr.contains(marker),
            "{label}: 静的 LayerStacks net の読み込みに失敗した ('{marker}')\n\
             stdout={stdout}\nstderr={stderr}"
        );
    }
}
