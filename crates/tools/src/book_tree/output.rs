use super::model::{Evaluator, NEGAMAX_EXACT_CALLS, Tree, Values, child, remove_candidates, side};
use crate::book_backprop::{BackpropOptions, DrawValues, MergeMode, backprop_file_with};
use crate::book_db::{BOOK_HEADER, BookDb};
use crate::common::io::write_atomic;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

pub(super) const NODE_MOVES: &str = "node_moves.tsv";
pub(super) const NODE_MOVES_HEADER: &str =
    "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank";

/// 根から両方の手番で伝播後の 1 位の手を辿った線。値はすべてプラスが先手良しの向き。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct MainLine {
    pub root: String,
    /// 根の手数
    pub ply: u32,
    /// 根の伝播後の値 (根に手が無ければ null)
    pub value: Option<i32>,
    /// 根の直接の読みの 1 位の値
    pub direct: Option<i32>,
    pub moves: Vec<MainMove>,
    pub end: MainEnd,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct MainMove {
    /// 指す前の局面の、根から辿った手数
    pub ply: u32,
    #[serde(rename = "move")]
    pub mv: String,
    /// 指す前の局面でのこの手の伝播後の値 (唯一手で先の局面をまだ読んでいなければ null)
    pub value: Option<i32>,
    /// 指した後の局面の直接の読みの 1 位の値 (まだ読んでいなければ null)
    pub direct: Option<i32>,
}

/// main が止まった理由。
#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum MainEnd {
    /// 最後の手の先の局面は、組み立てが止まった所で読みを待っている
    Unread,
    /// 最後の手の先の局面は木で伸ばさない (深さ・値の打ち切り、または読み終わった木の末端)
    Outside,
    /// 局面で入玉を宣言する
    Declaration,
    /// 局面に手が無い
    NoMoves,
    /// 最後の手で main の途中の局面に戻る
    Cycle,
}

fn fm(v: Option<i32>) -> String {
    v.map_or_else(|| "-".into(), |v| format!("{v:+}"))
}
fn rows_for<'a>(values: &'a Values, key: &str) -> Result<&'a BTreeMap<String, i32>> {
    values.get(key).context("評価集合に局面がありません")
}

impl Tree {
    fn set_registration_fingerprint(&self, status: &mut serde_json::Value) {
        if self.reading_conditions.len() == 1
            && let Some(Some(fingerprint)) = self.reading_conditions.first()
            && super::schema::valid_fingerprint(fingerprint)
        {
            status["fingerprint"] = json!(fingerprint);
        }
    }

    pub fn write_outputs(&self) -> Result<bool> {
        std::fs::create_dir_all(&self.def.out)?;
        remove_candidates(&self.def.out)?;
        let all: BTreeSet<_> = self.nodes.keys().cloned().collect();
        let rule_set = self.reach(&self.rule);
        let replace = self.negamax(&all)?;
        let rule = self.negamax(&rule_set)?;
        let pending = self.unresolved(&replace);
        // 延長は補助的な読みなので、延長区間だけの未解決手では登録を止めない。
        let ready = pending.iter().all(|(key, rows)| {
            self.level[key] >= self.def.depth
                || self.normal_unresolved.as_ref().is_some_and(|original| {
                    rows.iter()
                        .all(|(_, mv)| !original.get(key).is_some_and(|moves| moves.contains(mv)))
                })
        });
        let mut status = json!({
            "ready": ready,
            "unresolved": pending,
            "depth": self.def.depth,
            "extend": self.def.extend,
            "stop": self.def.stop,
            "stop_run": self.def.stop_run,
            "draw_black": self.def.draw_black.unwrap_or(self.def.draw),
            "draw_white": self.def.draw_white.unwrap_or(self.def.draw),
        });
        if let Some(skip) = self.def.skip {
            status["skip"] = json!(skip);
        }
        if self.def.settle_rounds > 0 {
            status["settle_rounds_used"] = json!(self.settle_rounds_used);
            status["unsettled"] = json!(super::lines::unsettled(self)?);
        }
        self.set_merged_rounds(&mut status);
        self.set_registration_fingerprint(&mut status);
        write_atomic(
            &self.def.out.join("registration_status.json"),
            &serde_json::to_string_pretty(&status)?,
        )?;
        // 後段は d*.jsonl を全て読むため、以前の定義の読みを残さない。
        for entry in std::fs::read_dir(&self.def.out)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('d') && name.ends_with(".jsonl") && entry.file_type()?.is_file() {
                std::fs::remove_file(entry.path())?;
            }
        }
        self.write_levels(&self.def.out)?;
        let mut report = String::new();
        for key in &self.root_order {
            let candidates = quoted_list(&self.candidates[key]);
            if side(key) == self.def.own {
                writeln!(
                    report,
                    "根 {key} 候補 {candidates} 比べる手 {}",
                    self.compare[key].as_deref().unwrap_or("None")
                )?;
            } else {
                writeln!(report, "根 (相手の手番) {key} 伸ばす手 {candidates}")?;
            }
        }
        for (round, added) in &self.round_reports {
            writeln!(report, "伸ばし直しの局面 {added} ({round} 回目)")?;
        }
        if !ready {
            writeln!(
                report,
                "未展開手が上回る局面 {}: 登録禁止。伸ばし直し回数を増やして再開する",
                pending.len()
            )?;
            write_atomic(&self.def.out.join("report.txt"), &report)?;
            super::service::monitor(&self.def.out.join("STATUS"), "NOT_READY\n");
            return Ok(false);
        }
        self.write_db("tree.db", &all, &self.edge, &replace)?;
        self.write_db("tree_rule.db", &rule_set, &self.rule, &rule)?;
        let min_result = backprop_file_with(
            &self.def.out.join("tree.db"),
            &self.def.out.join("tree_bp_min.db"),
            None,
            DrawValues::default(),
            MergeMode::Min,
            BackpropOptions::default(),
        )
        .and_then(|_| BookDb::read(&self.def.out.join("tree_bp_min.db")));
        let min = match min_result {
            Ok(min) => min,
            Err(error) => {
                eprintln!("book_backprop (min、参考) が失敗した: {error:#}");
                writeln!(report, "book_backprop (min、参考) が失敗した: {error:#}")?;
                BookDb::default()
            }
        };
        let root_side = side(self.roots.keys().next().context("根がありません")?);
        let sgn = if root_side == "b" { 1 } else { -1 };
        for key in self.roots.keys() {
            let compare = self.compare[key].as_deref().unwrap_or("None");
            writeln!(report, "\n根 {key} | 比べる手 (実戦の手でない読みの最上位): {compare}")?;
            writeln!(
                report,
                "手 | 読み (手番の側) | 伝播後 replace | 伝播後 min | replace (プラス = 先手良し) | 規則の枝だけの replace (プラス = 先手良し) | d = 比べる手との差 (プラス = 先手良し) | 読んだ局面 | 実戦の手 | replace の読み筋"
            )?;
            let mut cands = self.candidates[key].clone();
            for mv in self.edge.get(key).into_iter().flatten() {
                if !cands.contains(mv) {
                    cands.push(mv.clone());
                }
            }
            let raw = self.raw_rows(key);
            let values = rows_for(&replace, key)?;
            let vc = self.compare[key].as_ref().and_then(|m| values.get(m)).copied();
            for mv in &cands {
                let c = child(key, mv)?;
                let v = values.get(mv).copied();
                let w = min
                    .entries
                    .get(key)
                    .and_then(|e| e.moves.iter().find(|m| m.move_usi.as_ref() == Some(mv)))
                    .map(|m| m.value);
                let d = if Some(mv) == self.compare[key].as_ref() {
                    None
                } else {
                    v.zip(vc).map(|(v, c)| sgn * (v - c))
                };
                let n = self
                    .reach_from(vec![c.clone()], &self.edge)
                    .iter()
                    .filter(|k| self.nodes[*k].structural_move().is_none())
                    .count();
                let game = if self.game.get(key).is_some_and(|g| g.contains(mv)) {
                    "○"
                } else {
                    ""
                };
                let read = raw.get(mv).map_or_else(
                    || {
                        if self.nodes[key].skipped.is_some() {
                            "短い読みで選択 (本読みなし)".into()
                        } else if self.nodes[key].forced_move.is_some() {
                            "唯一の合法手 (読みなし)".into()
                        } else {
                            "MultiPV の外".into()
                        }
                    },
                    ToString::to_string,
                );
                writeln!(
                    report,
                    "{mv} | {read} | {} | {} | {} | {} | {} | {n} | {game} | {mv} {}",
                    fm(v),
                    fm(w),
                    fm(v.map(|v| v * sgn)),
                    fm(rule.get(key).and_then(|r| r.get(mv)).map(|v| v * sgn)),
                    fm(d),
                    self.pv(&c, &replace)?
                )?;
            }
            if root_side == self.def.own {
                let best = cands.iter().filter_map(|m| values.get(m)).max();
                let above: Vec<_> = self.nodes[key]
                    .lines()
                    .iter()
                    .filter(|p| !cands.contains(&p.mv) && best.is_some_and(|v| p.cp > *v))
                    .map(|p| p.mv.clone())
                    .collect();
                if !above.is_empty() {
                    writeln!(
                        report,
                        "警告: 伸ばしていない手の読みの値が、候補の伝播後の 1 位を上回る (その手も伸ばしてから決める): {}",
                        quoted_list(&above)
                    )?;
                }
            }
        }
        let game_children: Vec<_> = self
            .roots
            .keys()
            .flat_map(|k| self.game.get(k).into_iter().flatten().filter_map(|m| child(k, m).ok()))
            .collect();
        let under_game = self.reach_from(game_children, &self.edge);
        let own_sign = if self.def.own == "b" { 1 } else { -1 };
        let mut own_rows = Vec::new();
        for key in self.reach(&self.edge) {
            if side(&key) != self.def.own
                || (self.nodes[&key].lines().is_empty()
                    && self.nodes[&key].structural_move().is_none())
            {
                continue;
            }
            let values = rows_for(&replace, &key)?;
            let ranked = self.rank(&key, values, values.keys().cloned());
            let an = ranked.first().context("候補手がありません")?;
            let edges = self.edge.get(&key).filter(|e| !e.is_empty());
            let ex = if let Some(edges) = edges {
                self.rank(&key, values, edges.iter().cloned())[0].clone()
            } else {
                an.clone()
            };
            let gm = self.game.get(&key).and_then(|g| g.first()).map(String::as_str).unwrap_or("-");
            let gv = values.get(gm).copied();
            let ev = values.get(&ex).copied();
            let why = if let Some(edges) = edges {
                if edges.contains(an) {
                    "伸ばした手"
                } else {
                    "伸ばしていない手"
                }
            } else if self.stops(&key) {
                "止めた (値の絶対値が STOP 以上)"
            } else {
                "出口 (伸ばしていない)"
            };
            let mut moves = String::new();
            for mv in &ranked {
                if !moves.is_empty() {
                    moves.push(' ');
                }
                write!(moves, "{mv}:{}", fm(values.get(mv).copied()))?;
            }
            own_rows.push(vec![
                key.clone(),
                self.ply[&key].to_string(),
                ex,
                fm(ev),
                fm(ev.map(|v| v * own_sign)),
                an.clone(),
                why.into(),
                fm(values.get(an).map(|v| v * own_sign)),
                gm.into(),
                fm(gv.map(|v| v * own_sign)),
                fm(ev.zip(gv).map(|(v, g)| v - g)),
                if under_game.contains(&key) {
                    "○".into()
                } else {
                    String::new()
                },
                moves,
            ]);
        }
        own_rows.sort_by_key(|r| r[1].parse::<u32>().unwrap_or(0));
        let under = own_rows.iter().filter(|r| r[11] == "○").count();
        writeln!(
            report,
            "\n読んだ局面 {} | 規則の枝だけで届く局面 {} | こちらの手番で伸ばした局面 {} (うち実戦の手の下 {under}、own_nodes.tsv)",
            self.nodes.values().filter(|node| node.structural_move().is_none()).count(),
            rule_set.len(),
            own_rows.len()
        )?;
        write_atomic(&self.def.out.join("report.txt"), &report)?;
        write_atomic(&self.def.out.join(NODE_MOVES), &self.node_moves(&replace)?)?;
        let mut own = "key\tply\t伸ばした手の中の 1 位\t値 (手番の側)\t値 (プラス = 先手良し)\t全体の 1 位\t全体の 1 位は\t全体の 1 位の値 (プラス = 先手良し)\t実戦の手\t実戦の手の値 (プラス = 先手良し)\t実戦の手の 1 位からの差 (手番の側)\t実戦の手の下\t手ごとの値 (手番の側)\n".to_owned();
        for row in own_rows {
            writeln!(own, "{}", row.join("\t"))?;
        }
        // 登録材料は全ての成果物が完成してから公開する。
        write_atomic(&self.def.out.join("own_nodes.tsv"), &own)?;
        super::service::monitor(&self.def.out.join("STATUS"), "DONE\n");
        Ok(true)
    }

    /// 両方の手番の局面の手ごとの伝播後の値。行き先が木の局面でない手は 直接の読みのまま並べる。
    fn node_moves(&self, replace: &Values) -> Result<String> {
        let mut text = format!("{NODE_MOVES_HEADER}\n");
        for key in self.reach(&self.edge) {
            let reading = &self.nodes[&key];
            if reading.lines().is_empty() && reading.structural_move().is_none() {
                continue;
            }
            let values = rows_for(replace, &key)?;
            let level = self.level[&key];
            let edges = self.edge.get(&key);
            for (rank, mv) in self.rank(&key, values, values.keys().cloned()).iter().enumerate() {
                writeln!(
                    text,
                    "{key}\t{}\t{level}\t{}\t{}\t{mv}\t{}\t{}\t{}",
                    self.ply[&key],
                    self.def.depth.saturating_sub(level),
                    reading.effective_nodes(),
                    values[mv],
                    u8::from(edges.is_some_and(|e| e.contains(mv))),
                    rank + 1
                )?;
            }
        }
        Ok(text)
    }

    fn write_db(
        &self,
        name: &str,
        nodes: &BTreeSet<String>,
        edges: &BTreeMap<String, BTreeSet<String>>,
        values: &Values,
    ) -> Result<()> {
        let mut db = format!("{BOOK_HEADER}\n");
        for key in nodes {
            let mut rows = if self.nodes[key].structural_move().is_some() {
                values[key].clone()
            } else {
                self.raw_rows(key)
            };
            for mv in edges.get(key).into_iter().flatten() {
                let c = child(key, mv)?;
                if !rows.contains_key(mv)
                    && let Some(value) = self.nodes.get(&c).and_then(|node| {
                        if node.structural_move().is_some() {
                            values.get(&c)?.values().copied().max()
                        } else {
                            node.lines().first().map(|pv| pv.cp)
                        }
                    })
                {
                    rows.insert(mv.clone(), -value);
                }
            }
            writeln!(db, "sfen {key} {}", self.ply[key])?;
            for mv in self.rank(key, &rows, rows.keys().cloned()) {
                writeln!(db, "{mv} none {} 0 1", rows[&mv])?;
            }
        }
        write_atomic(&self.def.out.join(name), &db)
    }

    /// 合流だけで終わった settle の回を数えない木だけ、その回数を状態に足す。
    fn set_merged_rounds(&self, status: &mut serde_json::Value) {
        if self.def.settle_ignore_merged {
            status["settle_rounds_merged"] = json!(self.settle_rounds_merged);
        }
    }

    /// 局面の読みを深さごとの `d<深さ>.jsonl` に書く。
    fn write_levels(&self, dir: &Path) -> Result<()> {
        let mut levels: BTreeMap<usize, String> = BTreeMap::new();
        let mut tags: BTreeMap<usize, usize> = BTreeMap::new();
        for (key, reading) in &self.nodes {
            let d = self.level[key];
            let mut reading = reading.clone();
            reading.ply = self.ply[key];
            let index = tags.entry(d).or_default();
            *index += 1;
            reading.tag = format!("d{d}_{index:04}");
            let out = levels.entry(d).or_default();
            writeln!(out, "{}", serde_json::to_string(&reading)?)?;
        }
        for (d, contents) in levels {
            write_atomic(&dir.join(format!("d{d}.jsonl")), &contents)?;
        }
        Ok(())
    }

    /// 組めた所までの木を、読み終わった木と同じ形 (`d*.jsonl`・`node_moves.tsv`) で `dir` に書き、
    /// 根ごとの main を返す。`missing` は組み立てが止まった所で読みの無い局面。
    /// 途中の登録可否を記録しても、完了の印は書かない。
    pub(super) fn write_snapshot(
        &self,
        dir: &Path,
        missing: &BTreeSet<String>,
        partial_registration: bool,
    ) -> Result<Vec<MainLine>> {
        std::fs::create_dir_all(dir)?;
        let all: BTreeSet<_> = self.nodes.keys().cloned().collect();
        // node_moves.tsv の値と main の辿りで、伝播のグラフを共有する。
        let propagation = self.propagation(&all)?;
        let replace = Self::values(&propagation, &all, NEGAMAX_EXACT_CALLS);
        self.write_levels(dir)?;
        let moves = self.node_moves(&replace)?;
        write_atomic(&dir.join(NODE_MOVES), &moves)?;
        if partial_registration {
            let unsettled = if self.def.settle_rounds > 0 {
                super::lines::unsettled(self).map(|lines| lines.len())
            } else {
                Ok(0)
            };
            let mut status = json!({
                "partial": true,
                "ready": unsettled.is_ok() && !self.failed && moves.lines().nth(1).is_some(),
                "round": self.round,
                "settle_rounds_used": self.settle_rounds_used,
                "unsettled": unsettled.ok(),
                "unresolved": self.unresolved(&replace),
                "missing": missing.len(),
                "missing_positions": missing,
            });
            self.set_merged_rounds(&mut status);
            self.set_registration_fingerprint(&mut status);
            write_atomic(&dir.join("registration_status.json"), &status.to_string())?;
        }
        let mut evaluator = propagation.evaluator(NEGAMAX_EXACT_CALLS);
        self.root_order
            .iter()
            .map(|root| self.main_line(root, &mut evaluator, missing))
            .collect()
    }

    /// 根から、両方の手番で伝播後の 1 位の手を、木の局面が続く間辿る。`tree lines` と同じく、
    /// 通った局面を祖先として伝播に渡し、main の途中に戻る手を引き分けの値で比べる。
    fn main_line(
        &self,
        root: &str,
        evaluator: &mut Evaluator<'_>,
        missing: &BTreeSet<String>,
    ) -> Result<MainLine> {
        let sente = |key: &str, v: i32| if side(key) == "b" { v } else { -v };
        // 入玉宣言の読みは候補手を持たないが、宣言の値を 1 行目に持つ。
        let direct = |key: &str| self.nodes[key].multipv.first().map(|pv| sente(key, pv.cp));
        let mut line = MainLine {
            root: root.to_owned(),
            // 局面の手数は別の根からの合流で小さくなり得るので、根に指定した手数を使う。
            ply: self.roots.get(root).or_else(|| self.ply.get(root)).copied().unwrap_or_default(),
            value: None,
            direct: None,
            moves: Vec::new(),
            end: MainEnd::Outside,
        };
        if !self.nodes.contains_key(root) {
            line.end = if missing.contains(root) {
                MainEnd::Unread
            } else {
                MainEnd::Outside
            };
            return Ok(line);
        }
        line.direct = direct(root);
        let mut key = root.to_owned();
        let mut path = BTreeSet::new();
        loop {
            let position = evaluator.position(&key, &mut path).context("伝播の読みがありません")?;
            // 唯一手の局面は直接の候補手を持たず、先の局面を読むまで伝播後の行が無い。
            // 宣言できる局面は、伝播と同じく、伸ばした盤上の手が無いときだけ宣言で終える。
            let Some(mv) = position
                .best
                .clone()
                .or_else(|| self.nodes[&key].structural_move().map(str::to_owned))
            else {
                line.end = if self.nodes[&key].bestmove == "win" {
                    if line.moves.is_empty() {
                        line.value = line.direct;
                    }
                    MainEnd::Declaration
                } else {
                    MainEnd::NoMoves
                };
                break;
            };
            let value = position.rows.get(&mv).map(|&v| sente(&key, v));
            if line.moves.is_empty() {
                line.value = value;
            }
            let next = child(&key, &mv)?;
            path.insert(key.clone());
            let read = self.nodes.contains_key(&next);
            line.moves.push(MainMove {
                // 局面の手数は合流した経路の最小なので、根から辿った手数で数える。
                ply: line.ply + line.moves.len() as u32,
                mv,
                value,
                direct: if read { direct(&next) } else { None },
            });
            if path.contains(&next) {
                line.end = MainEnd::Cycle;
                break;
            }
            if !read {
                line.end = if missing.contains(&next) {
                    MainEnd::Unread
                } else {
                    MainEnd::Outside
                };
                break;
            }
            key = next;
        }
        Ok(line)
    }

    fn pv(&self, start: &str, values: &Values) -> Result<String> {
        let mut key = start.to_owned();
        let mut pv = Vec::new();
        for _ in 0..16 {
            let Some(rows) = values.get(&key) else {
                break;
            };
            let Some(edges) = self.edge.get(&key).filter(|e| !e.is_empty()) else {
                break;
            };
            let ranked = self.rank(&key, rows, edges.iter().cloned());
            let Some(mv) = ranked.first() else {
                break;
            };
            pv.push(mv.clone());
            key = child(&key, mv)?;
        }
        Ok(pv.join(" "))
    }
}

fn quoted_list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|m| format!("'{m}'")).collect::<Vec<_>>().join(", "))
}
