use super::*;

// 状態の上位 bit は、王手を続ける側の番を表す。反転を含む奇数周では役割が入れ替わる。
fn bit(s: u32) -> u8 {
    if s & CHECK == 0 { 1 } else { 2 }
}
fn other(s: u32, e: u32) -> u32 {
    (e & !CHECK) | (!s & CHECK)
}

const CORE: u8 = 4;

pub(super) struct Cycles {
    flags: Vec<u8>,
    states: Vec<u32>,
    removed: Vec<u32>,
}

impl Cycles {
    pub(super) fn new(g: &Graph, rev: &Reverse, work: &mut Work<'_, '_>) -> Result<Self> {
        let mut flags = filled(g.nodes, 0u8)?;
        // 王手を出せる局面と受ける局面だけが循環の候補になる。
        for v in 0..g.nodes {
            work.tick()?;
            for &e in g.edges(v) {
                if e & CHECK != 0 {
                    flags[v] |= 2;
                    flags[node(e)] |= 1;
                }
            }
        }
        let mutual = cyclic(g, rev, &mut flags, true, work)?;
        if !mutual.is_empty() {
            return Err(Error::MutualCheck {
                nodes: mutual,
                keys: Vec::new(),
            });
        }
        let states = cyclic(g, rev, &mut flags, false, work)?;
        let removed = buffer(states.len())?;
        Ok(Self {
            flags,
            states,
            removed,
        })
    }

    pub(super) fn checker(&self, v: usize) -> bool {
        self.flags[v] & (2 * CORE) != 0
    }

    fn alive(&self, s: u32) -> bool {
        self.flags[node(s)] & bit(s) != 0
    }

    pub(super) fn safety(
        &mut self,
        g: &Graph,
        rev: &Reverse,
        front: &mut Front,
        level: i32,
        work: &mut Work<'_, '_>,
    ) -> Result<()> {
        for &s in &self.states {
            work.tick()?;
            let v = node(s);
            let winner = g.white[v] as usize ^ (s >> 31) as usize;
            if front.solution.value[v] == 0 && g.win[winner] >= level {
                self.flags[v] |= bit(s);
            } else {
                self.flags[v] &= !bit(s);
            }
        }
        self.peel(g, rev, front, false, work)?;
        // 通常の伝播を先に尽くしたので、勝つ側の未確定局面には集合外の確定済みの勝ち手がない。
        for &s in &self.states {
            work.tick()?;
            if !self.alive(s) {
                continue;
            }
            let v = node(s);
            if front.solution.value[v] != 0 {
                return Err(Error::Format(format!("局面 {v} で双方が勝ちを保証しています")));
            }
            if s & CHECK == 0 {
                let j = g.edges(v).iter().position(|&e| self.alive(other(s, e))).expect("安全な手");
                front.admit(v, level, j as u32);
            } else {
                front.admit(v, -level, NO_MOVE);
            }
        }
        Ok(())
    }

    pub(super) fn avoid(
        &mut self,
        g: &Graph,
        rev: &Reverse,
        front: &mut Front,
        work: &mut Work<'_, '_>,
    ) -> Result<()> {
        for &s in &self.states {
            work.tick()?;
            let v = node(s);
            let x = front.solution.value[v];
            let winner = g.white[v] as usize ^ (s >> 31) as usize;
            let gain = if s & CHECK == 0 { x } else { -x };
            if (0..g.win[winner]).contains(&gain) {
                self.flags[v] |= bit(s);
            } else {
                self.flags[v] &= !bit(s);
            }
        }
        self.peel(g, rev, front, true, work)?;
        if let Some(&s) = self.states.iter().find(|&&s| self.alive(s)) {
            return Err(Error::Format(format!("局面 {} で王手を止められません", node(s))));
        }
        Ok(())
    }

    // 勝ちの判定では未確定の手、反則回避では同値の手だけが循環に残り得る。
    // 王手側が離脱できる順に保証手を固定すると、王手が続く間はこの順を必ず遡る。
    fn peel(
        &mut self,
        g: &Graph,
        rev: &Reverse,
        front: &mut Front,
        avoid: bool,
        work: &mut Work<'_, '_>,
    ) -> Result<()> {
        let Solution { value, choice } = &mut front.solution;
        // 伝播を尽くした後だけ呼ぶため、空の待ち列を集合内の手の残数に使える。
        debug_assert_eq!(front.tail, 0);
        let count = &mut front.queue;
        let relevant = |v: usize, e: u32| value[node(e)] == -value[v];
        self.removed.clear();
        for &s in &self.states {
            work.tick()?;
            if !self.alive(s) {
                continue;
            }
            let v = node(s);
            if s & CHECK == 0 {
                count[v] = g
                    .edges(v)
                    .iter()
                    .filter(|&&e| relevant(v, e) && self.alive(other(s, e)))
                    .count() as u32;
                if count[v] == 0 {
                    self.removed.push(s);
                }
            } else if avoid {
                let exit = g
                    .edges(v)
                    .iter()
                    .position(|&e| relevant(v, e) && (e & CHECK == 0 || !self.alive(other(s, e))));
                if g.leaf[v] == value[v] {
                    choice[v] = LEAF;
                    self.removed.push(s);
                } else if let Some(j) = exit {
                    choice[v] = j as u32;
                    self.removed.push(s);
                }
            } else {
                // left には未確定の葉や、閾値を満たさない出口も含まれる。
                let checks = g
                    .edges(v)
                    .iter()
                    .filter(|&&e| e & CHECK != 0 && self.alive(other(s, e)))
                    .count();
                if checks != front.left[v] as usize {
                    self.removed.push(s);
                }
            }
        }
        for &s in &self.removed {
            self.flags[node(s)] &= !bit(s);
        }
        while let Some(s) = self.removed.pop() {
            work.tick()?;
            for &e in rev.parents(node(s)) {
                let parent = other(s, e);
                let v = node(parent);
                if !self.alive(parent) || !relevant(v, s) {
                    continue;
                }
                if parent & CHECK == 0 {
                    count[v] -= 1;
                    if count[v] != 0 {
                        continue;
                    }
                } else {
                    if e & CHECK == 0 {
                        continue;
                    }
                    if avoid {
                        choice[v] = index(g, v, node(s) as u32 | CHECK);
                    }
                }
                self.flags[v] &= !bit(parent);
                self.removed.push(parent);
            }
        }
        Ok(())
    }
}

// 非再帰の Kosaraju 法。双方の王手は役割を区別せず、王手だけの辺をたどる。
fn cyclic(
    g: &Graph,
    rev: &Reverse,
    flags: &mut [u8],
    mutual: bool,
    work: &mut Work<'_, '_>,
) -> Result<Vec<u32>> {
    let mut capacity = 0;
    for f in flags.iter_mut() {
        *f &= 3;
        capacity += if mutual {
            usize::from(*f == 3)
        } else {
            f.count_ones() as usize
        };
    }
    let candidate = |f: u8, s: u32| if mutual { f & 3 == 3 } else { f & bit(s) != 0 };
    let next = |s: u32, e: u32| if mutual { e & !CHECK } else { other(s, e) };
    let mut order = buffer(capacity)?;
    let mut stack = buffer(capacity)?;
    for v in 0..g.nodes {
        work.tick()?;
        for root in [v as u32, v as u32 | CHECK] {
            if (mutual && root & CHECK != 0)
                || !candidate(flags[v], root)
                || flags[v] & (bit(root) << 4) != 0
            {
                continue;
            }
            flags[v] |= bit(root) << 4;
            stack.push((root, 0u32));
            while let Some((s, j)) = stack.last_mut() {
                work.tick()?;
                let Some(&e) = g.edges(node(*s)).get(*j as usize) else {
                    order.push(*s);
                    stack.pop();
                    continue;
                };
                *j += 1;
                if (mutual || *s & CHECK != 0) && e & CHECK == 0 {
                    continue;
                }
                let t = next(*s, e);
                let f = &mut flags[node(t)];
                if candidate(*f, t) && *f & (bit(t) << 4) == 0 {
                    *f |= bit(t) << 4;
                    stack.push((t, 0));
                }
            }
        }
    }
    drop(stack);
    let mut members = buffer(capacity)?;
    let mut size = 0;
    for &root in order.iter().rev() {
        if flags[node(root)] & (bit(root) << 4) == 0 {
            continue;
        }
        members.clear();
        members.push(root);
        flags[node(root)] &= !(bit(root) << 4);
        let mut i = 0;
        let mut self_loop = false;
        while i < members.len() {
            work.tick()?;
            let s = members[i];
            i += 1;
            for &e in rev.parents(node(s)) {
                let t = next(s, e);
                if (mutual || t & CHECK != 0) && e & CHECK == 0 {
                    continue;
                }
                self_loop |= t == s;
                if flags[node(t)] & (bit(t) << 4) != 0 {
                    flags[node(t)] &= !(bit(t) << 4);
                    members.push(t);
                }
            }
        }
        if members.len() > 1 || self_loop {
            size += members.len();
            for &s in &members {
                flags[node(s)] |= CORE * bit(s);
            }
        }
    }
    drop((order, members));
    let mut result = buffer(size)?;
    for (v, f) in flags.iter_mut().enumerate() {
        work.tick()?;
        for s in [v as u32, v as u32 | CHECK] {
            if *f & (CORE * bit(s)) != 0 {
                result.push(s);
            }
        }
        *f &= if mutual { 3 } else { 3 * CORE };
    }
    Ok(result)
}
