//! 元の手が値を保つ局面では、保証手を元の手に替える。

use super::*;

/// 勝つ側の局面の状態。負ける側の局面では、葉に着くと決まっていない同値の手の残数を使う。
const WAITING: u32 = 0;
/// 元の手ではない同値の手で葉に着ける。
const READY: u32 = 1;
const DONE: u32 = 2;

/// 止まった所から別の手で続ける見直しの回数。何度も止まる定跡で、時間が局面数の 2 乗に延びないようにする。
const PASSES: usize = 32;

/// 葉に着くと決まった局面を、元の手だけを使って広げる。止まったら、葉に着くと決まった別の手を 1 局面で使って続ける。
///
/// 決まった局面からは決まった局面へしか進まないので、残りの局面を元の解のままにしても循環は増えない。
pub(super) fn keep(
    g: &Graph,
    rev: &Reverse,
    cycles: &Cycles,
    front: &mut Front,
    work: &mut Work<'_, '_>,
) -> Result<()> {
    if g.kept.is_empty() {
        return Ok(());
    }
    let mut spread = Spread {
        g,
        rev,
        solution: &mut front.solution,
        state: &mut front.left,
        queue: &mut front.queue,
        head: 0,
        tail: 0,
    };
    for v in 0..g.nodes {
        work.tick()?;
        spread.start(v, cycles.checker(v));
    }
    spread.run(work)?;
    for _ in 0..PASSES {
        let before = spread.tail;
        for v in 0..g.nodes {
            work.tick()?;
            if spread.solution.value[v] > 0 && spread.state[v] == READY {
                let choice = spread.other(v)?;
                spread.settle(v, choice);
                spread.run(work)?;
            }
        }
        if spread.tail == before {
            break;
        }
    }
    Ok(())
}

struct Spread<'a> {
    g: &'a Graph,
    rev: &'a Reverse,
    solution: &'a mut Solution,
    state: &'a mut [u32],
    queue: &'a mut [u32],
    head: usize,
    tail: usize,
}

impl Spread<'_> {
    fn equal(&self, v: usize, edge: u32) -> bool {
        self.solution.value[node(edge)] == -self.solution.value[v]
    }

    /// 値を保つ元の手。
    fn kept(&self, v: usize) -> Option<u32> {
        let j = match self.g.kept[v] {
            KEPT_NONE => return None,
            KEPT_LEAF => return (self.g.leaf[v] == self.solution.value[v]).then_some(LEAF),
            j => u32::from(j),
        };
        self.equal(v, self.g.edges(v)[j as usize]).then_some(j)
    }

    fn push(&mut self, v: usize) {
        self.queue[self.tail] = v as u32;
        self.tail += 1;
    }

    fn settle(&mut self, v: usize, choice: u32) {
        self.solution.choice[v] = choice;
        self.state[v] = DONE;
        self.push(v);
    }

    fn start(&mut self, v: usize, checker: bool) {
        let x = self.solution.value[v];
        let kept = self.kept(v);
        if x > 0 {
            self.state[v] = WAITING;
            if self.g.leaf[v] == x {
                if kept.is_none_or(|choice| choice == LEAF) {
                    self.settle(v, LEAF);
                } else {
                    self.state[v] = READY;
                }
            }
            return;
        }
        // 王手を続ける側になり得る局面では、王手をやめられる手を元の解が選んでいる。王手には替えない。
        if let Some(choice) = kept
            && (!checker || choice == LEAF || self.g.edges(v)[choice as usize] & CHECK == 0)
        {
            self.solution.choice[v] = choice;
        }
        if x < 0 {
            self.state[v] = self.g.edges(v).iter().filter(|&&e| self.equal(v, e)).count() as u32;
            if self.state[v] == 0 {
                self.push(v);
            }
        }
    }

    /// 決まった局面を親へ伝え尽くす。
    fn run(&mut self, work: &mut Work<'_, '_>) -> Result<()> {
        while self.head < self.tail {
            work.tick()?;
            let w = self.queue[self.head] as usize;
            self.head += 1;
            let x = -self.solution.value[w];
            for &e in self.rev.parents(w) {
                let v = node(e);
                if self.solution.value[v] != x {
                    continue;
                }
                if x < 0 {
                    self.state[v] -= 1;
                    if self.state[v] == 0 {
                        self.push(v);
                    }
                } else if self.state[v] != DONE {
                    let j = index(self.g, v, w as u32 | (e & CHECK));
                    if self.kept(v).is_none_or(|kept| kept == j) {
                        self.settle(v, j);
                    } else {
                        self.state[v] = READY;
                    }
                }
            }
        }
        Ok(())
    }

    /// 葉か、葉に着くと決まった局面へ進む手。
    fn other(&self, v: usize) -> Result<u32> {
        if self.g.leaf[v] == self.solution.value[v] {
            return Ok(LEAF);
        }
        let settled = |&e: &u32| self.equal(v, e) && self.state[node(e)] == 0;
        let j = self.g.edges(v).iter().position(settled);
        j.map(|j| j as u32)
            .ok_or_else(|| Error::Format(format!("局面 {v} に葉へ進む手がありません")))
    }
}
