//! 手順前後で同じ局面になる子を 1 つの節点にまとめる探索と、木の中の合流の計数。
//!
//! 共有する節点の鍵には局面と手数を入れ、直前の手が戻せる手か、盤面が経路上の局面と一致するなら
//! 親の鍵も連ねる。直前の手が駒取り・駒打ち・成り・歩香桂の移動なら前の手順を鍵から外す。
//! 手数を鍵に入れるので、辺は必ず手数の大きい節点へ向かい、循環しない。
//!
//! 千日手・連続王手・探索内同一局面・持駒の優劣は、葉を作った経路の履歴で判定して葉に残す。
//! 祖先が共有節点なら、その子孫は祖先より前の手順が違っても同じ節点になるので、祖先より前の局面と
//! 一致して閉じた葉の結果は別の手順にも使われる (捨て駒を取らせて打ち直すと数手でも起きる)。
//! その件数は [`TranspositionStats::path_results_crossing_shared`] で数える。

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::size_of;

use anyhow::Result;

use rshogi_core::position::Position;
use rshogi_core::types::{Color, PieceType};

/// 既に別の節点が同じ局面だった。
const SAME_POSITION: u8 = 1;
/// 既に別の節点が同じ鍵だった。
const SAME_GRAPH_KEY: u8 = 2;
/// 2 つ以上の辺から指されている。
const SHARED: u8 = 4;

/// 鍵は混ぜ合わせた乱数なので、下位 64 bit をそのまま表の添字に使う。
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = splitmix64(self.0 ^ u64::from(byte));
        }
    }

    fn write_u128(&mut self, value: u128) {
        self.0 = value as u64;
    }
}

type KeyBuild = BuildHasherDefault<KeyHasher>;

/// 1 回の探索で数えた、新しく作った子と、それを通った訪問。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TranspositionStats {
    /// 辺に子を付けた回数。
    pub links: u64,
    /// そのうち、同じ局面 (手順・手数を問わない) が既に木にあった回数。
    pub same_position: u64,
    /// そのうち、同じ鍵の節点が既にあった回数。グラフ探索ではその節点へつないだ回数。
    pub same_graph_key: u64,
    /// 逆伝播した訪問の数。
    pub playouts: u64,
    /// 経路に、作った時点で同じ局面が既にあった節点を含む訪問。
    pub through_same_position: u64,
    /// 経路に、同じ鍵の節点を含む訪問。グラフ探索では複数の辺から指される節点を通った訪問。
    pub through_same_graph_key: u64,
    /// 千日手・連続王手・探索内同一局面・持駒の優劣で閉じた、根以外の葉。
    pub path_results: u64,
    /// そのうち、祖先 (葉自身を含む) に同じ鍵の節点があったもの。
    pub path_results_below_shared: u64,
    /// そのうち、最も深い共有の祖先より上 (根を除く) の局面と盤面が一致したもの。
    /// 別の手順からその祖先に着くと結果が変わり得る。
    pub path_results_crossing_shared: u64,
}

impl std::fmt::Display for TranspositionStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let percent = |part: u64, whole: u64| {
            if whole == 0 {
                0.0
            } else {
                part as f64 * 100.0 / whole as f64
            }
        };
        write!(
            f,
            "links {} same_position {} ({:.2}%) same_graph_key {} ({:.2}%) playouts {} \
             through_same_position {} ({:.2}%) through_same_graph_key {} ({:.2}%) \
             path_results {} below_shared {} crossing_shared {}",
            self.links,
            self.same_position,
            percent(self.same_position, self.links),
            self.same_graph_key,
            percent(self.same_graph_key, self.links),
            self.playouts,
            self.through_same_position,
            percent(self.through_same_position, self.playouts),
            self.through_same_graph_key,
            percent(self.through_same_graph_key, self.playouts),
            self.path_results,
            self.path_results_below_shared,
            self.path_results_crossing_shared,
        )
    }
}

/// 子を付けるときに決まる鍵。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChildKeys {
    /// 盤面・持駒・手番だけの鍵。
    pub position: u128,
    /// 節点を共有する鍵。
    pub graph: u128,
}

/// 直列の木に並べる、節点ごとの鍵と合流の印。
pub(crate) struct Graph {
    share: bool,
    count: bool,
    keys: Vec<u128>,
    positions: Vec<u128>,
    flags: Vec<u8>,
    table: HashMap<u128, u32, KeyBuild>,
    seen_positions: HashSet<u128, KeyBuild>,
    stats: TranspositionStats,
}

/// 節点ごとに鍵・印・表へ使うバイト数の上限の見積もり。表は項目数の 8/7 倍を 2 の冪に切り上げた
/// 枠を持つので、項目 1 つあたり最大で枠 (鍵・値と制御 1 バイト) の 16/7 倍になる。
pub(crate) fn node_bytes(count: bool) -> usize {
    let slots = |entry: usize| (entry + 1) * 16 / 7 + 1;
    let vectors = 2 * size_of::<u128>() + size_of::<u8>();
    let table = slots(size_of::<(u128, u32)>());
    let positions = if count { slots(size_of::<u128>()) } else { 0 };
    vectors + table + positions
}

impl Graph {
    /// 節点 `nodes` 個分を先に確保する。探索中には確保しない。
    pub(crate) fn new(share: bool, count: bool, nodes: usize) -> Result<Option<Box<Self>>> {
        if !(share || count) {
            return Ok(None);
        }
        let mut graph = Box::new(Self {
            share,
            count,
            keys: Vec::new(),
            positions: Vec::new(),
            flags: Vec::new(),
            table: HashMap::default(),
            seen_positions: HashSet::default(),
            stats: TranspositionStats::default(),
        });
        graph.keys.try_reserve_exact(nodes)?;
        graph.positions.try_reserve_exact(nodes)?;
        graph.flags.try_reserve_exact(nodes)?;
        graph.table.try_reserve(nodes)?;
        if count {
            graph.seen_positions.try_reserve(nodes)?;
        }
        Ok(Some(graph))
    }

    pub(crate) fn shares(&self) -> bool {
        self.share
    }

    pub(crate) fn stats(&self) -> Option<TranspositionStats> {
        self.count.then_some(self.stats)
    }

    pub(crate) fn clear(&mut self) {
        self.keys.clear();
        self.positions.clear();
        self.flags.clear();
        self.table.clear();
        self.seen_positions.clear();
    }

    pub(crate) fn push_node(&mut self) {
        self.keys.push(0);
        self.positions.push(0);
        self.flags.push(0);
    }

    /// 根の鍵を置き、計数を始める。根は手順を持たないので、鍵は局面と手数だけになる。
    pub(crate) fn begin(&mut self, root: &Position, fresh: bool) {
        self.stats = TranspositionStats::default();
        if !fresh {
            return;
        }
        let keys = root_keys(root);
        self.keys[0] = keys.graph;
        self.positions[0] = keys.position;
        if self.count {
            self.seen_positions.insert(keys.position);
        }
        self.table.insert(keys.graph, 0);
    }

    /// 持ち越した木の節点の並びを替えた後で、表と印を作り直す。
    pub(crate) fn retain(&mut self, order: impl Iterator<Item = (usize, usize)>, count: usize) {
        debug_assert!(!self.share, "a shared graph is never compacted");
        for (new, old) in order {
            self.keys[new] = self.keys[old];
            self.positions[new] = self.positions[old];
        }
        self.keys.truncate(count);
        self.positions.truncate(count);
        self.flags.clear();
        self.flags.resize(count, 0);
        self.table.clear();
        self.seen_positions.clear();
        for (node, (&key, &position)) in self.keys.iter().zip(&self.positions).enumerate() {
            let mut flags = 0;
            if !self.seen_positions.insert(position) {
                flags |= SAME_POSITION;
            }
            if self.table.insert(key, node as u32).is_some() {
                flags |= SAME_GRAPH_KEY;
            }
            self.flags[node] = flags;
        }
    }

    /// 局面 `pos` (親から 1 手進めた後、根から `depth` 手) の既存の節点を返す。
    /// 新しい節点を作るなら `None` を返し、`record_new` で登録する。
    pub(crate) fn find(&mut self, parent: usize, pos: &Position, depth: usize) -> FindResult {
        let keys = child_keys(pos, self.keys[parent], depth);
        if self.count {
            self.stats.links += 1;
        }
        if self.share
            && let Some(&node) = self.table.get(&keys.graph)
        {
            let node = node as usize;
            self.flags[node] |= SHARED;
            if self.count {
                self.stats.same_position += 1;
                self.stats.same_graph_key += 1;
            }
            return FindResult::Existing(node);
        }
        FindResult::New(keys)
    }

    pub(crate) fn record_new(&mut self, node: usize, keys: ChildKeys) {
        self.keys[node] = keys.graph;
        self.positions[node] = keys.position;
        if self.share {
            self.table.insert(keys.graph, node as u32);
        }
        if !self.count {
            return;
        }
        let mut flags = 0;
        if !self.seen_positions.insert(keys.position) {
            flags |= SAME_POSITION;
            self.stats.same_position += 1;
        }
        if !self.share && self.table.insert(keys.graph, node as u32).is_some() {
            flags |= SAME_GRAPH_KEY;
            self.stats.same_graph_key += 1;
        }
        self.flags[node] |= flags;
    }

    pub(crate) fn is_shared(&self, node: usize) -> bool {
        self.flags[node] & SHARED != 0
    }

    /// 逆伝播する訪問の経路にある節点 (根を除く) の印を数える。
    pub(crate) fn record_playout(&mut self, nodes: impl Iterator<Item = usize>) {
        if !self.count {
            return;
        }
        let flags = nodes.fold(0, |flags, node| flags | self.flags[node]);
        self.stats.playouts += 1;
        if flags & SAME_POSITION != 0 {
            self.stats.through_same_position += 1;
        }
        if flags & (SAME_GRAPH_KEY | SHARED) != 0 {
            self.stats.through_same_graph_key += 1;
        }
    }
}

impl Graph {
    /// 根から `nodes` (深さ 1 から順の節点) をたどった葉 `pos` が、経路で決まる結果で閉じた。
    pub(crate) fn record_path_result(
        &mut self,
        pos: &Position,
        nodes: impl Iterator<Item = usize>,
    ) {
        if !self.count {
            return;
        }
        self.stats.path_results += 1;
        let mut length = 0;
        let mut shared = None;
        for (depth, node) in (1..).zip(nodes) {
            length = depth;
            if self.flags[node] & (SAME_GRAPH_KEY | SHARED) != 0 {
                shared = Some(depth);
            }
        }
        let Some(shared) = shared else {
            return;
        };
        self.stats.path_results_below_shared += 1;
        let index = pos.state_index();
        let board = pos.state().board_key;
        if (1..shared).any(|depth| pos.state_at(index - (length - depth)).board_key == board) {
            self.stats.path_results_crossing_shared += 1;
        }
    }
}

pub(crate) enum FindResult {
    Existing(usize),
    New(ChildKeys),
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Zobrist 鍵と独立に、盤上の駒・持駒・手番を混ぜた 64 bit。
/// Zobrist 鍵は表の値の xor なので、2 つを並べた 128 bit で別の局面が衝突する見込みを下げる。
fn fingerprint(pos: &Position) -> u64 {
    let mut sum = 0u64;
    let mut occupied = pos.occupied();
    while !occupied.is_empty() {
        let square = occupied.pop();
        let piece = pos.piece_on(square);
        sum = sum.wrapping_add(splitmix64(
            ((piece.index() as u64) << 8 | square.index() as u64) ^ 0x5bd1_e995_7f4a_7c15,
        ));
    }
    let hands =
        u64::from(pos.hand(Color::Black).raw()) | u64::from(pos.hand(Color::White).raw()) << 32;
    sum ^ splitmix64(hands ^ (pos.side_to_move() as u64).wrapping_mul(0xd6e8_feb8_6659_fd93))
}

fn position_key(pos: &Position) -> u128 {
    u128::from(pos.key()) << 64 | u128::from(fingerprint(pos))
}

fn combine(state: u128, value: u128) -> u128 {
    let high = splitmix64((state >> 64) as u64 ^ splitmix64((value >> 64) as u64));
    let low = splitmix64(state as u64 ^ splitmix64(value as u64 ^ 0xa076_1d64_78bd_642f));
    u128::from(high) << 64 | u128::from(low)
}

fn with_ply(key: u128, pos: &Position) -> u128 {
    combine(key, pos.game_ply() as u128 * 0x0001_0000_0001_0000_0001_0000_0001)
}

pub(crate) fn root_keys(pos: &Position) -> ChildKeys {
    let position = position_key(pos);
    ChildKeys {
        position,
        graph: with_ply(position, pos),
    }
}

/// 根から `depth` 手の局面の鍵。`parent` は親の節点の鍵。
pub(crate) fn child_keys(pos: &Position, parent: u128, depth: usize) -> ChildKeys {
    let position = position_key(pos);
    let own = with_ply(position, pos);
    let graph = if separates_history(pos, depth) {
        own
    } else {
        combine(parent, own)
    };
    ChildKeys { position, graph }
}

/// 直前の手より前の局面へ戻るには駒の取り合いが要り、盤面も経路上のどの局面とも違うか。
fn separates_history(pos: &Position, depth: usize) -> bool {
    let state = pos.state();
    let mv = state.last_move;
    let piece = pos.piece_on(mv.to());
    let one_way = mv.is_drop()
        || mv.is_promotion()
        || state.captured_piece.is_some()
        || matches!(piece.piece_type(), PieceType::Pawn | PieceType::Lance | PieceType::Knight);
    one_way && !repeats_in_tree(pos, depth)
}

/// 根を除く経路上の局面に、盤面と手番が同じものがあるか。根より前と根は手数が同じなら共通。
fn repeats_in_tree(pos: &Position, depth: usize) -> bool {
    let index = pos.state_index();
    let board = pos.state().board_key;
    (1..depth).any(|distance| pos.state_at(index - distance).board_key == board)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::types::Move;

    fn walk(sfen: &str, moves: &[&str]) -> (Position, Vec<ChildKeys>) {
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        let mut keys = vec![root_keys(&pos)];
        for (depth, text) in moves.iter().enumerate() {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            pos.do_move(mv, pos.gives_check(mv));
            let parent = keys.last().unwrap().graph;
            keys.push(child_keys(&pos, parent, depth + 1));
        }
        (pos, keys)
    }

    const HIRATE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";

    #[test]
    fn pawn_transposition_shares_the_node() {
        let (a, a_keys) = walk(HIRATE, &["7g7f", "3c3d", "2g2f"]);
        let (b, b_keys) = walk(HIRATE, &["2g2f", "3c3d", "7g7f"]);
        assert_eq!(a.key(), b.key());
        assert_eq!(a_keys[3], b_keys[3]);
    }

    #[test]
    fn transposition_ending_with_a_reversible_move_keeps_the_path() {
        let (a, a_keys) = walk(HIRATE, &["7g7f", "3c3d", "3i4h"]);
        let (b, b_keys) = walk(HIRATE, &["3i4h", "3c3d", "7g7f"]);
        assert_eq!(a.key(), b.key());
        assert_eq!(a_keys[3].position, b_keys[3].position);
        // 7g7f で終わる b は前の手順を外し、銀で終わる a は親の鍵を連ねる。
        assert_ne!(a_keys[3].graph, b_keys[3].graph);
    }

    #[test]
    fn same_board_with_a_repetition_on_only_one_path_is_not_shared() {
        // a は 4 手前と同じ盤面に戻る連続王手の千日手、b は同じ盤面に初めて着く。
        let root = "3k5/5R3/9/9/9/9/9/9/K8 w - 1";
        let (a, a_keys) = walk(root, &["6a5a", "4b5b", "5a4a", "5b4b", "4a5a"]);
        let (b, b_keys) = walk(root, &["6a7a", "4b4c", "7a6b", "4c4b", "6b5a"]);
        assert_eq!(a.key(), b.key());
        assert_eq!(a.game_ply(), b.game_ply());
        assert_eq!(a_keys[5].position, b_keys[5].position);
        assert_ne!(a_keys[5].graph, b_keys[5].graph);
        assert!(repeats_in_tree(&a, 5));
        assert!(!repeats_in_tree(&b, 5));
    }
}
