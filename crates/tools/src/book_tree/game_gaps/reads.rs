//! 対局で指した側が長く読んだ手を、条件つきの台帳の行に変換する。

use super::super::journal::{self, Pv, Reading, Record, Settings, Stop, Validity};
use super::*;

#[derive(Args, Debug)]
pub(in crate::book_tree) struct GameReadsArgs {
    /// csa_client の JSON Lines (1 ファイル 1 局)
    #[arg(long, required = true)]
    games: Vec<PathBuf>,
    /// 対象の対局者名の部分文字列。片側だけへの一致が必要
    #[arg(long)]
    player: String,
    /// 対局で使ったエンジンの実行ファイルの SHA-256
    #[arg(long)]
    engine_sha256: String,
    /// ファイルを指す USI option の内容の SHA-256 (`<option>=<SHA-256>`、繰り返し可)
    #[arg(long = "content-sha256")]
    content_sha256: Vec<String>,
    /// SPSAParamsFile を渡していない対局で、エンジンの隣の spsa.params の SHA-256 (置いていなければ `absent`)
    #[arg(long)]
    implicit_spsa_sha256: Option<String>,
    /// 条件から外す USI option の名前 (繰り返し可)
    #[arg(long = "ignore-option")]
    ignore_options: Vec<String>,
    /// 取り込む読みのノード数の下限
    #[arg(long, default_value_t = 1_000_000_000)]
    min_nodes: u64,
    /// 条件の表。指定すると、既にある条件の行を conditions_add に出さない
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 書き出す台帳 (JSON Lines)。既にあれば拒否する
    #[arg(long)]
    out: PathBuf,
    /// conditions.tsv に足す行の候補 (TSV)。既にあれば拒否する
    #[arg(long)]
    conditions_out: PathBuf,
}

#[derive(Deserialize)]
struct MoveEval {
    score_cp: Option<i32>,
    score_mate: Option<i32>,
    score_bound: Option<serde_json::Value>,
    depth: Option<u32>,
    nodes: Option<u64>,
    time_ms: Option<u64>,
    #[serde(default)]
    pv: Vec<String>,
}

#[derive(Default)]
struct Counts {
    games: u64,
    own_moves: u64,
    no_eval: u64,
    bound: u64,
    pv_mismatch: u64,
    short: u64,
    written: u64,
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn mate_cp(n: i32) -> Result<i32> {
    let distance = n.checked_abs().context("詰み手数が範囲外です")?;
    ensure!(distance <= 30000, "詰み手数が範囲外です");
    // mate 0 は手番の側が詰まされた局面の読みなので負けの側にする。
    Ok((30000 - distance) * if n > 0 { 1 } else { -1 })
}

/// 対局の meta の USI option から、時間で止めた読みの条件を作る。
fn game_settings(args: &GameReadsArgs, usi_options: &[String]) -> Result<Settings> {
    ensure!(
        !args.ignore_options.iter().any(|n| n.eq_ignore_ascii_case("SPSAParamsFile")),
        "SPSAParamsFile は探索の値を変えるので条件から外せません"
    );
    let mut options = BTreeMap::new();
    let mut names = BTreeSet::new();
    for text in usi_options {
        let (k, v) = text
            .split_once('=')
            .with_context(|| format!("USI option が K=V ではありません: {text}"))?;
        let (k, v) = (k.trim(), v.trim());
        ensure!(
            !k.is_empty()
                && !k.contains(['\r', '\n'])
                && !v.contains(['\r', '\n'])
                && names.insert(k.to_ascii_lowercase()),
            "重複または不正な USI option です: {k}"
        );
        if args.ignore_options.iter().any(|name| name.eq_ignore_ascii_case(k)) {
            continue;
        }
        options.insert(k.to_owned(), v.to_owned());
    }
    let get = |options: &BTreeMap<String, String>, name: &str| {
        options
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(k, v)| (k.clone(), v.clone()))
    };
    let threads: usize = get(&options, "Threads")
        .context("USI option に Threads がありません")?
        .1
        .parse()
        .context("Threads が整数ではありません")?;
    let hash: u32 = get(&options, "USI_Hash")
        .context("USI option に USI_Hash がありません")?
        .1
        .parse()
        .context("USI_Hash が整数ではありません")?;
    let multipv: usize = get(&options, "MultiPV")
        .map(|(_, v)| v.parse())
        .transpose()
        .context("MultiPV が整数ではありません")?
        .unwrap_or(1);
    ensure!(
        threads > 0 && hash > 0 && multipv > 0,
        "Threads・USI_Hash・MultiPV は正数が必要です"
    );
    // 千日手の値を渡していない対局もあるので、無ければ条件にも読みにも入れない (エンジンの既定のまま)。
    for name in ["DrawValueBlack", "DrawValueWhite"] {
        let Some((k, v)) = get(&options, name) else {
            continue;
        };
        ensure!(k == name, "{name} の大文字小文字が違います: {k}");
        let value: i32 = v.parse().with_context(|| format!("{name} が整数ではありません"))?;
        ensure!((-30000..=30000).contains(&value), "{name} は -30000〜30000 が必要です");
        options.insert(k, value.to_string());
    }
    for (name, value) in [
        ("Threads", threads.to_string()),
        ("USI_Hash", hash.to_string()),
        ("MultiPV", multipv.to_string()),
    ] {
        if let Some((k, _)) = get(&options, name) {
            options.remove(&k);
        }
        options.insert(name.into(), value);
    }
    let mut content_sha256 = BTreeMap::new();
    for text in &args.content_sha256 {
        let (k, v) = text
            .split_once('=')
            .context("--content-sha256 は <option>=<SHA-256> の形が必要です")?;
        ensure!(hex64(v), "--content-sha256 の値は 64 桁の 16 進が必要です: {k}");
        ensure!(options.contains_key(k), "--content-sha256 の {k} が USI option にありません");
        ensure!(
            content_sha256.insert(k.to_owned(), v.to_ascii_lowercase()).is_none(),
            "--content-sha256 の {k} が重なっています"
        );
    }
    // 評価関数の内容で条件を分ける。パスだけでは同じ置き場の別のモデルを区別できない。
    let model = ["EvalFile", "EvalDir"].into_iter().find(|k| options.contains_key(*k));
    let model = model.context("USI option に EvalFile / EvalDir がありません")?;
    ensure!(
        content_sha256.contains_key(model),
        "--content-sha256 で {model} の内容の SHA-256 を指定してください"
    );
    // SPSAParamsFile を渡さないとエンジンは隣の spsa.params を読むので、tree serve の条件と同じく内容か不在を指紋に入れる。
    if options.keys().any(|k| k.eq_ignore_ascii_case("SPSAParamsFile")) {
        ensure!(
            args.implicit_spsa_sha256.is_none(),
            "SPSAParamsFile を渡した対局には --implicit-spsa-sha256 を指定しません"
        );
    } else {
        let value = args.implicit_spsa_sha256.as_deref().context(
            "SPSAParamsFile を渡していない対局です。エンジンの隣の spsa.params の SHA-256 (無ければ absent) を --implicit-spsa-sha256 で指定してください",
        )?;
        ensure!(
            value == "absent" || hex64(value),
            "--implicit-spsa-sha256 は 64 桁の 16 進か absent が必要です"
        );
        content_sha256.insert("implicit:SPSAParamsFile".into(), value.to_ascii_lowercase());
    }
    let mut settings = Settings {
        fingerprint: String::new(),
        version: journal::VERSION.into(),
        engine_sha256: args.engine_sha256.to_ascii_lowercase(),
        options,
        content_sha256,
        nodes: 0,
        stop: Stop::Time,
        multipv,
        hash,
        engine_version: None,
        shallow: false,
    };
    settings.fingerprint = settings.computed_fingerprint()?;
    Ok(settings)
}

/// 条件の名前と conditions.tsv の行。
fn condition_row(settings: &Settings, label: &str) -> Result<(String, String)> {
    let name = format!("game-{}", &settings.fingerprint[..8]);
    let option = |k: &str| settings.options.get(k).cloned().unwrap_or_default();
    let note = format!("csa_client の対局の読み ({label})");
    ensure!(!note.contains(['\r', '\n', '\t']), "対局者名が TSV に書けません");
    let fields = [
        name.clone(),
        settings.fingerprint.clone(),
        "time".into(),
        String::new(),
        option("Threads"),
        settings.hash.to_string(),
        settings.multipv.to_string(),
        option("DrawValueBlack"),
        option("DrawValueWhite"),
        settings.engine_sha256.clone(),
        settings.content_sha256.get("EvalFile").cloned().unwrap_or_default(),
        String::new(),
        note,
    ];
    Ok((name, fields.join("\t")))
}

struct Converter<'a> {
    args: &'a GameReadsArgs,
    counts: Counts,
    validity: Validity,
    conditions: BTreeMap<String, (String, String)>,
    out: File,
}

impl Converter<'_> {
    fn game(&mut self, path: &Path) -> Result<()> {
        let name = path.to_string_lossy().into_owned();
        // 置き場によらず同じ読みが同じ行になるよう、tag と出所はファイル名と内容から作る。
        let content = journal::digest(path)?;
        let file = path.file_name().context("ファイル名がありません")?.to_string_lossy();
        let mut meta = None;
        let mut own = None;
        let mut settings = None;
        let mut results = 0;
        let mut rows = Vec::new();
        seeds::visit_json(path, |_, v| {
            match v["type"].as_str() {
                Some("meta") => {
                    ensure!(meta.is_none(), "meta が複数あります");
                    let cmd = &v["engine_cmd"];
                    let label = |side: &str| -> Result<String> {
                        Ok(cmd[format!("label_{side}")]
                            .as_str()
                            .with_context(|| format!("label_{side} がありません"))?
                            .to_owned())
                    };
                    let (black, white) = (label("black")?, label("white")?);
                    let side = own_side(&black, &white, &self.args.player)?;
                    let options: Vec<String> = serde_json::from_value(
                        cmd[if side == "b" {
                            "usi_options_black"
                        } else {
                            "usi_options_white"
                        }]
                        .clone(),
                    )
                    .context("usi_options がありません")?;
                    let s = game_settings(self.args, &options)?;
                    let label = if side == "b" { black } else { white };
                    meta = Some(label);
                    own = Some(side);
                    settings = Some(s);
                }
                Some("move") => rows.push(v),
                Some("result") => results += 1,
                Some(_) => {}
                None => anyhow::bail!("type がありません"),
            }
            Ok(())
        })?;
        ensure!(
            results == 1 && meta.is_some(),
            "csa_client の 1 局の JSON Lines (meta と result が 1 つずつ) が必要です"
        );
        let (label, own, settings) = (
            meta.unwrap_or_default(),
            own.unwrap_or_default(),
            settings.context("条件がありません")?,
        );
        self.counts.games += 1;
        let (cname, row) = condition_row(&settings, &label)?;
        self.conditions.entry(settings.fingerprint.clone()).or_insert((cname, row));
        for v in rows {
            if v["side_to_move"].as_str() != Some(own.as_str()) {
                continue;
            }
            self.counts.own_moves += 1;
            let mv = v["move_usi"].as_str().context("move_usi がありません")?;
            let Some(eval) = Option::<MoveEval>::deserialize(&v["eval"])? else {
                self.counts.no_eval += 1;
                continue;
            };
            if eval.score_bound.is_some() {
                self.counts.bound += 1;
                continue;
            }
            let cp = match (eval.score_cp, eval.score_mate) {
                (Some(cp), _) => cp,
                (None, Some(n)) => mate_cp(n)?,
                (None, None) => {
                    self.counts.no_eval += 1;
                    continue;
                }
            };
            // 伝播で値を足し引きしても溢れない範囲に限る。
            ensure!(
                cp.unsigned_abs() <= i32::MAX as u32 / 2,
                "{name} {ply_text}: 評価値が範囲外です",
                ply_text = v["ply"]
            );
            if eval.pv.first().map(String::as_str) != Some(mv) {
                self.counts.pv_mismatch += 1;
                continue;
            }
            let (Some(nodes), Some(depth)) = (eval.nodes, eval.depth) else {
                self.counts.no_eval += 1;
                continue;
            };
            if nodes < self.args.min_nodes {
                self.counts.short += 1;
                continue;
            }
            let sfen = v["sfen_before"].as_str().context("sfen_before がありません")?;
            let root = parse_root(&format!("sfen {sfen}"))?;
            let multipv = vec![Pv {
                mv: mv.to_owned(),
                cp,
                depth,
            }];
            let ply = v["ply"].as_u64().context("ply がありません")?;
            let reading = Reading {
                skipped: None,
                forced_move: None,
                tag: format!(
                    "game:{:x}",
                    Sha256::digest(format!("{content}\t{ply}\t{}", settings.fingerprint))
                ),
                ply: root.ply,
                key: root.key,
                nodes_limit: None,
                time_limit_ms: None,
                nodes: Some(nodes),
                sec: eval.time_ms.unwrap_or_default() as f64 / 1000.0,
                threads: settings.threads()?,
                hash: settings.hash,
                draw: settings.draw().into(),
                multipv,
                bestmove: mv.to_owned(),
                milestones: Default::default(),
            };
            let record = Record {
                kind: journal::VERSION.into(),
                settings: settings.clone(),
                provenance: format!("game:{file}:sha256={}:ply={ply}", &content[..16]),
                prefetch: false,
                reading,
            };
            record
                .reading
                .validate(&record.settings)
                .with_context(|| format!("{name} {ply} 手目: 台帳の行として検査を通りません"))?;
            ensure!(self.validity.valid(&record)?, "{name} {ply} 手目: 条件の指紋が合いません");
            serde_json::to_writer(&mut self.out, &record)?;
            self.out.write_all(b"\n")?;
            self.counts.written += 1;
        }
        Ok(())
    }
}

pub(in crate::book_tree) fn run(mut args: GameReadsArgs) -> Result<()> {
    ensure!(!args.player.is_empty(), "--player は空にできません");
    ensure!(hex64(&args.engine_sha256), "--engine-sha256 は 64 桁の 16 進が必要です");
    args.games = args.games.iter().map(|p| p.canonicalize()).collect::<std::io::Result<_>>()?;
    args.games.sort();
    args.games.dedup();
    let schema = args.schema.as_deref().map(|dir| Schema::load(Some(dir))).transpose()?;
    let schema_paths = args.schema.as_deref().map(schema::paths).unwrap_or_default();
    let mut inputs: Vec<(&str, &Path)> =
        args.games.iter().map(|p| ("--games", p.as_path())).collect();
    inputs.extend(schema_paths.iter().map(|p| ("--schema", p.as_path())));
    for out in [&args.out, &args.conditions_out] {
        ensure!(!out.try_exists()?, "出力先が既にあります: {}", out.display());
        reject_same_file(out, &inputs)?;
    }
    reject_same_file(&args.conditions_out, &[("--out", args.out.as_path())])?;
    let mut converter = Converter {
        args: &args,
        counts: Counts::default(),
        validity: Validity::default(),
        conditions: BTreeMap::new(),
        out: tempfile::tempfile()?,
    };
    for path in &args.games {
        converter.game(path).with_context(|| format!("棋譜: {}", path.display()))?;
    }
    let mut conditions = tempfile::tempfile()?;
    writeln!(conditions, "{}", schema::CONDITIONS)?;
    let mut added = 0;
    for (fingerprint, (name, row)) in &converter.conditions {
        if let Some(schema) = &schema {
            if schema.condition(fingerprint).is_ok() {
                continue;
            }
            ensure!(
                schema.fingerprint_for(name).is_none(),
                "条件名 {name} が conditions.tsv の別の条件と重なっています"
            );
        }
        writeln!(conditions, "{row}")?;
        added += 1;
    }
    copy_output(&mut converter.out, &args.out)?;
    copy_output(&mut conditions, &args.conditions_out)?;
    let c = &converter.counts;
    eprintln!(
        "{} 局、--player の側の手 {} (書き出した読み {}、評価値・深さ・ノード数のどれかが無い {}、bound {}、読み筋の先頭が指し手と違う {}、ノード数が下限未満 {})、条件 {} (conditions_add に {})",
        c.games,
        c.own_moves,
        c.written,
        c.no_eval,
        c.bound,
        c.pv_mismatch,
        c.short,
        converter.conditions.len(),
        added
    );
    Ok(())
}

#[cfg(test)]
mod tests;
