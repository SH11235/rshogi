use super::{CloseAlternativesArgs, ReachWeight, WeightSource, descending_weight_key, walk};
use crate::book_tree::{
    exits::disk::{Sorter, read_record},
    master_index::{DiskIndex, MasterIndex},
    reply_graph::HIRATE_KEY,
    walk::WalkContinuation,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, BufWriter, Read, Seek, Write},
};

pub(super) struct ReachIndex {
    observed: DiskIndex,
    inherited: DiskIndex,
}

struct Observation<'a> {
    key: &'a str,
    ply: usize,
    weight: f64,
}

impl<'a> Observation<'a> {
    fn parse(record: &'a str) -> Result<(Self, &'a str)> {
        let mut cells = record.splitn(4, '\t');
        let key = cells.next().context("到達局面がありません")?;
        let ply = cells.next().context("到達手数がありません")?.parse()?;
        let weight = cells.next().context("到達重みがありません")?.parse()?;
        let moves = cells.next().context("walk の手の欄がありません")?;
        Ok((Self { key, ply, weight }, moves))
    }

    fn select(records: &'a [String], ply: Option<usize>) -> Result<Option<(Self, &'a str)>> {
        let mut first = None;
        for record in records {
            let obs = Self::parse(record)?;
            if Some(obs.0.ply) == ply {
                return Ok(Some(obs));
            }
            first.get_or_insert(obs);
        }
        Ok(first)
    }
}

#[derive(Clone, Copy)]
struct Inherited<'a> {
    ply: usize,
    weight: ReachWeight,
    parent: &'a str,
    mv: &'a str,
}

impl<'a> Inherited<'a> {
    fn parse(record: &'a str) -> Result<Self> {
        let mut cells = record.split('\t').skip(1);
        let ply = cells.next().context("継承先の手数がありません")?.parse()?;
        let value = cells.next().context("継承した重みがありません")?.parse()?;
        let anchor_ply = cells.next().context("継承元の手数がありません")?.parse()?;
        let parent = cells.next().context("継承経路の親局面がありません")?;
        let mv = cells.next().context("継承経路の手がありません")?;
        Ok(Self {
            ply,
            weight: ReachWeight {
                value,
                source: WeightSource::Inherited,
                anchor_ply,
            },
            parent,
            mv,
        })
    }
}

impl ReachIndex {
    pub(super) fn build(
        master: &mut MasterIndex,
        args: &CloseAlternativesArgs,
        src: &mut walk::Sources,
        side: &'static str,
        budget: &mut VisitBudget,
    ) -> Result<Self> {
        let from = walk::WalkFrom {
            start: HIRATE_KEY,
            start_moves: &[],
            overrides: &HashMap::new(),
        };
        let options = walk::WalkOptions {
            max_ply: 80,
            floor: args.weight_floor,
            cont_max: 0,
            opp: walk::OppOptions {
                min_games: 3,
                book_diff: 30,
                book_best: 0.9,
                book_first: false,
            },
        };
        let mut visits = BufWriter::new(tempfile::tempfile()?);
        let mut count = 0;
        let mut anchors = Sorter::new();
        walk::visit_positions(
            &mut |key| {
                Ok(master
                    .rows(key)?
                    .into_iter()
                    .find(|r| r.get("role") == "main")
                    .map(|r| r.get("move").to_owned()))
            },
            src,
            side,
            &from,
            options,
            |key, ply, weight, path, continuation| {
                let ply = ply + 1;
                writeln!(visits, "{key}\t{ply}\t{weight}\t{}", path.join(" "))?;
                count += 1;
                let anchor = match continuation {
                    WalkContinuation::Frontier => Some((&[][..], weight)),
                    WalkContinuation::Opponent {
                        followed,
                        rare_weight,
                    } if rare_weight > 0.0 => Some((followed, rare_weight)),
                    WalkContinuation::Own | WalkContinuation::Opponent { .. } => None,
                };
                if let Some((followed, anchor_weight)) = anchor
                    && weight >= args.weight_floor
                    && !budget.truncated
                {
                    anchors.push(
                        vec![
                            descending_weight_key(anchor_weight),
                            format!("{ply:020}"),
                            key.to_owned(),
                        ],
                        format!("{key}\t{ply}\t{anchor_weight}\t{}", followed.join(" ")),
                    )?;
                }
                Ok(())
            },
        )?;
        let mut visits = BufReader::new(visits.into_inner()?);
        visits.rewind()?;
        let observed = DiskIndex::build(visits.by_ref().lines().map(|r| Ok(r?)), count / 4)?;
        let inherited = DiskIndex::build(std::iter::empty(), args.max_visits / 4)?;
        let mut reach = Self {
            observed,
            inherited,
        };
        if budget.truncated {
            return Ok(reach);
        }

        let pending = tempfile::NamedTempFile::new()?;
        let mut writer = BufWriter::new(pending.reopen()?);
        let mut reader = BufReader::new(pending.reopen()?);
        let mut anchors = anchors.finish()?;
        while let Some(record) = read_record(&mut anchors)? {
            let (anchor, followed) = Observation::parse(&record.value)?;
            let key = anchor.key;
            // 重い継承元から順に訪れ、循環や合流で同じ局面を再展開しない。
            if !reach.inherited.records(key)?.is_empty() {
                continue;
            }
            if followed.is_empty() {
                reach.inherited.insert(&format!(
                    "{key}\t{}\t{}\t{}\t\t",
                    anchor.ply, anchor.weight, anchor.ply
                ))?;
            }
            let mut parent = format!("{key}\t{}", anchor.ply);
            while !parent.is_empty() {
                let (key, ply) =
                    parent.trim_end().split_once('\t').context("継承経路の手数がありません")?;
                let position = (key, ply.parse()?);
                let followed = if position.1 == anchor.ply {
                    followed
                } else {
                    ""
                };
                reach.extend(master, position, side, (&anchor, followed), budget, &mut writer)?;
                if budget.truncated {
                    return Ok(reach);
                }
                writer.flush()?;
                parent.clear();
                reader.read_line(&mut parent)?;
            }
        }
        Ok(reach)
    }

    fn extend(
        &mut self,
        master: &mut MasterIndex,
        (key, ply): (&str, usize),
        side: &str,
        (anchor, followed): (&Observation<'_>, &str),
        budget: &mut VisitBudget,
        pending: &mut impl Write,
    ) -> Result<()> {
        let mut rows = master.rows(key)?;
        let own = walk::black_to_move(key) == (side == "b");
        rows.retain(|row| {
            (row.get("role") == "main" || (!own && row.get("role") == "alt"))
                && !followed.split_whitespace().any(|mv| mv == row.get("move"))
        });
        rows.sort_unstable_by(|a, b| a.get("move").cmp(b.get("move")));
        for row in rows {
            if !budget.visit() {
                break;
            }
            let mv = row.get("move");
            let child = walk::advance(key, mv)?;
            if child == anchor.key || !self.inherited.records(&child)?.is_empty() {
                continue;
            }
            let ply = ply + 1;
            self.inherited.insert(&format!(
                "{child}\t{ply}\t{}\t{}\t{key}\t{mv}",
                anchor.weight, anchor.ply
            ))?;
            writeln!(pending, "{child}\t{ply}")?;
        }
        Ok(())
    }

    pub(super) fn get(
        &mut self,
        key: &str,
        ply: Option<usize>,
    ) -> Result<Option<(usize, ReachWeight)>> {
        let records = self.observed.records(key)?;
        if let Some((obs, _)) = Observation::select(&records, ply)? {
            let weight = ReachWeight {
                value: obs.weight,
                source: WeightSource::Walk,
                anchor_ply: obs.ply,
            };
            return Ok(Some((obs.ply, weight)));
        }
        let records = self.inherited.records(key)?;
        records
            .first()
            .map(|record| Inherited::parse(record).map(|step| (step.ply, step.weight)))
            .transpose()
    }

    pub(super) fn path(&mut self, key: &str, ply: usize, weight: ReachWeight) -> Result<String> {
        let mut at = key.to_owned();
        let mut moves = Vec::new();
        for _ in weight.anchor_ply..ply {
            let records = self.inherited.records(&at)?;
            let step = Inherited::parse(records.first().context("継承経路がありません")?)?;
            moves.push(step.mv.to_owned());
            at = step.parent.to_owned();
        }
        let records = self.observed.records(&at)?;
        let (_, anchor_moves) = Observation::select(&records, Some(weight.anchor_ply))?
            .context("継承元の walk の到達記録がありません")?;
        if moves.is_empty() {
            return Ok(anchor_moves.to_owned());
        }
        moves.extend(anchor_moves.split_whitespace().rev().map(str::to_owned));
        moves.reverse();
        Ok(moves.join(" "))
    }
}

pub(super) struct VisitBudget {
    pub(super) remaining: usize,
    pub(super) truncated: bool,
}

impl VisitBudget {
    fn visit(&mut self) -> bool {
        if let Some(remaining) = self.remaining.checked_sub(1) {
            self.remaining = remaining;
            true
        } else {
            self.truncated = true;
            false
        }
    }

    pub(super) fn report(&self, mut stderr: impl Write) -> Result<()> {
        if self.truncated {
            writeln!(stderr, "close-alternatives: --max-visits の上限で打ち切りました")?;
        }
        Ok(())
    }
}
