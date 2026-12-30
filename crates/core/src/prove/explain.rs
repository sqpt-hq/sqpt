//! 証明できなかった grain と合計について、どの JOIN で行が増えたかと、直し方を調べる。

use super::*;

/// 行を増やす JOIN
#[derive(Debug, Clone, PartialEq)]
pub struct Fanout {
    /// クエリの中の表の番号
    pub table: usize,
    /// すべての JOIN を直すと、この JOIN では行が増えなくなる（grain なら宣言どおりに証明できる）とわかった直し方
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fix {
    /// 列を使っていない LEFT JOIN を消す
    DropJoin,
    /// 結合に使う列ごとに1行にまとめてから結合する
    Aggregate {
        /// まとめる単位の列
        keys: Vec<usize>,
        /// ON のうち、まとめる前の WHERE に移す条件
        filters: Vec<Expr>,
        /// ほかに使っていて、集計が必要な列
        others: Vec<usize>,
    },
}

/// 出力の1行が、実際には何を表すか
#[derive(Debug, Clone, PartialEq)]
pub enum Unit {
    /// これらの表の行の組につき1行
    Rows(Vec<usize>),
    /// GROUP BY のこれらのキーの組につき1行
    Keys(Vec<usize>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Explanation {
    pub unit: Option<Unit>,
    pub fanouts: Vec<Fanout>,
    /// 出力に加えれば grain になる、元の表の列。すでに出力にあるものも含む
    pub key: Vec<(usize, usize)>,
}

/// 満たすべき条件を保ったまま、前から順に減らす
pub(super) fn minimal<T: Clone + PartialEq>(all: Vec<T>, enough: impl Fn(&[T]) -> bool) -> Option<Vec<T>> {
    if !enough(&all) {
        return None;
    }
    let mut kept = all.clone();
    for x in &all {
        let less: Vec<T> = kept.iter().filter(|y| *y != x).cloned().collect();
        if enough(&less) {
            kept = less;
        }
    }
    Some(kept)
}

impl Prover<'_> {
    fn rows_from(&self, start: Vec<Attr>, fds: &[Fd]) -> bool {
        let c = closure(start, fds);
        (0..self.q.tables.len()).all(|t| c.contains_key(&Attr::Row(t)))
    }

    /// クエリのうち、`t` の ON 以外にある式
    fn elsewhere(&self, t: usize) -> Vec<&Expr> {
        let q = self.q;
        let on = q
            .tables
            .iter()
            .enumerate()
            .filter(|(u, _)| *u != t)
            .filter_map(|(_, x)| x.on.as_ref());
        on.chain(&q.items).chain(&q.where_).chain(&q.group_by).chain(&q.having).collect()
    }

    /// 直し方と、直した後に成り立つ「左側の列から、この表の行が決まる」関係
    fn fix(&self, t: usize) -> Option<(Fix, Fd)> {
        let table = &self.q.tables[t];
        let of_t = |e: &Expr| e.columns().into_iter().filter(|(u, _)| *u == t).map(|(_, c)| c).collect::<Vec<_>>();
        let used: BTreeSet<usize> = self.elsewhere(t).into_iter().flat_map(of_t).collect();
        let determined = |from| Fd {
            from,
            to: Attr::Row(t),
            deps: Deps::new(),
        };
        if self.is_left(t) && used.is_empty() {
            return Some((Fix::DropJoin, determined(vec![])));
        }
        let (mut keys, mut filters, mut outer) = (vec![], vec![], vec![]);
        for e in table.on.iter().flat_map(Expr::conjuncts) {
            let cols = e.columns();
            if let Expr::Bin(BinOp::Eq, a, b) = e
                && self.exact(a, b)
                && let (Expr::Col(u, x), Expr::Col(v, y)) = (&**a, &**b)
                && (*u == t) != (*v == t)
            {
                let (key, other) = if *u == t { (*x, (*v, *y)) } else { (*y, (*u, *x)) };
                if !keys.contains(&key) {
                    keys.push(key);
                }
                outer.push(Attr::Col(other.0, other.1));
            } else if !cols.is_empty() && cols.iter().all(|(u, _)| *u == t) {
                filters.push(e.clone());
            } else {
                // 1行ずつ左側と比べる条件があると、先にまとめられない
                return None;
            }
        }
        // まとめる単位の列だけの条件は、まとめた後でもそのまま使える
        filters.retain(|e| of_t(e).iter().any(|c| !keys.contains(c)));
        // ほかの表との結合に使う列は、まとめると意味が変わる
        let joined = (0..self.q.tables.len())
            .filter(|u| *u != t)
            .filter_map(|u| self.q.tables[u].on.as_ref());
        if keys.is_empty() || joined.flat_map(of_t).any(|c| !keys.contains(&c)) {
            return None;
        }
        let others = used.into_iter().filter(|c| !keys.contains(c)).collect();
        Some((Fix::Aggregate { keys, filters, others }, determined(outer)))
    }

    /// `start` から行が決まらず、左側の表の行からも決まらない表と、その直し方
    fn fanouts(&self, start: Vec<Attr>, only_left: bool) -> Vec<Fanout> {
        let known = closure(start.clone(), &self.fds);
        let tables: Vec<usize> = (1..self.q.tables.len())
            .filter(|t| !only_left || self.is_left(*t))
            .filter(|t| !known.contains_key(&Attr::Row(*t)))
            .filter(|t| !closure((0..*t).map(Attr::Row), &self.fds).contains_key(&Attr::Row(*t)))
            .collect();
        let fixes: Vec<_> = tables.iter().map(|t| self.fix(*t)).collect();
        // まとめる前の WHERE に移した等式は、まとめた後の結合ではわからなくなる
        let moved = |f: &Fd| {
            let Attr::Col(t, c) = f.to else { return false };
            let inside = f.from.iter().all(|a| matches!(a, Attr::Col(u, _) if *u == t));
            let filters = tables.iter().zip(&fixes).filter(|(u, _)| **u == t).flat_map(|(_, x)| match x {
                Some((Fix::Aggregate { filters, .. }, _)) => &filters[..],
                _ => &[],
            });
            let mut equal = filters.filter(|e| matches!(e, Expr::Bin(BinOp::Eq, ..)));
            inside && equal.any(|e| e.columns().contains(&(t, c)))
        };
        let mut fds: Vec<Fd> = self
            .fds
            .iter()
            .filter(|f| !moved(f))
            .map(|f| Fd {
                from: f.from.clone(),
                to: f.to.clone(),
                deps: f.deps.clone(),
            })
            .collect();
        let mut out = vec![];
        for (t, fix) in tables.iter().zip(fixes) {
            let fix = fix.map(|(fix, fd)| {
                fds.push(fd);
                fix
            });
            out.push(Fanout { table: *t, fix });
        }
        let after = closure(start, &fds);
        let solved = (0..self.q.tables.len())
            .filter(|t| !only_left || *t == 0 || self.is_left(*t))
            .all(|t| after.contains_key(&Attr::Row(t)));
        if !solved || out.iter().any(|f| f.fix.is_none()) {
            out.iter_mut().for_each(|f| f.fix = None);
        }
        out
    }

    fn unit(&self) -> Option<Unit> {
        let q = self.q;
        if !q.group_by.is_empty() {
            let enough = |keys: &[usize]| {
                let c = closure(keys.iter().map(|k| Attr::Key(*k)), &self.fds);
                (0..q.group_by.len()).all(|k| c.contains_key(&Attr::Key(k)))
            };
            return minimal((0..q.group_by.len()).collect(), enough).map(Unit::Keys);
        }
        if q.is_aggregate() || q.distinct {
            return None;
        }
        let enough = |rows: &[usize]| self.rows_from(rows.iter().map(|t| Attr::Row(*t)).collect(), &self.fds);
        minimal((0..q.tables.len()).collect(), enough).map(Unit::Rows)
    }

    /// 出力に加えれば grain になる列
    fn key_columns(&self, unit: &Option<Unit>) -> Vec<(usize, usize)> {
        let Some(Unit::Rows(tables)) = unit else { return vec![] };
        let grains: Option<Vec<_>> = tables
            .iter()
            .map(|t| Some(self.facts[*t].grains.first()?.0.iter().map(|c| (*t, *c)).collect::<Vec<_>>()))
            .collect();
        let enough = |cols: &[(usize, usize)]| self.rows_from(cols.iter().map(|(t, c)| Attr::Col(*t, *c)).collect(), &self.fds);
        grains.and_then(|g| minimal(g.concat(), enough)).unwrap_or_default()
    }
}

/// 証明できなかった契約の説明。grain と合計の契約のほかは None
pub fn explain(p: &Program, proof: &Proof, r: RelId, kind: &ClaimKind) -> Option<Explanation> {
    let q = p.rels[r].query()?;
    let prover = Prover::new(p, q, &proof.facts, None, Fault::None);
    match kind {
        ClaimKind::Grain(cols) => {
            let unit = prover.unit();
            let by_rows = matches!(unit, Some(Unit::Rows(_)));
            Some(Explanation {
                key: prover.key_columns(&unit),
                unit,
                fanouts: if by_rows {
                    prover.fanouts(cols.iter().map(|c| Attr::Out(*c)).collect(), false)
                } else {
                    vec![]
                },
            })
        }
        ClaimKind::SumEq(..) => Some(Explanation {
            unit: None,
            key: vec![],
            fanouts: prover.fanouts(vec![Attr::Row(0)], true),
        }),
        _ => None,
    }
}
