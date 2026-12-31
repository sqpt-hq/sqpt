//! 式がとりうる値の候補と、`case` の漏れ。

use super::rows::Truth;
use super::*;
use crate::eval::constant_truth;

/// 整数の範囲から候補を作るときの上限
const MAX_INTEGERS: usize = 32;

/// 1つの式と定数だけについての条件なら、その式を返す
fn subject(e: &Expr) -> Option<&Expr> {
    fn go<'e>(e: &'e Expr, found: &mut Option<&'e Expr>) -> bool {
        let mut is = |x: &'e Expr| match *found {
            Some(f) => f == x,
            None => {
                *found = Some(x);
                true
            }
        };
        match e {
            Expr::Bool(_) => true,
            Expr::Not(x) => go(x, found),
            Expr::Bin(BinOp::And | BinOp::Or, a, b) => go(a, found) && go(b, found),
            Expr::Bin(op, a, b) if op.is_comparison() => match (a.is_const(), b.is_const()) {
                (true, true) => true,
                (false, true) => is(a),
                (true, false) => is(b),
                (false, false) => false,
            },
            Expr::In(x, l, _) => l.iter().all(Expr::is_const) && (x.is_const() || is(x)),
            Expr::Between(x, a, b, _) => a.is_const() && b.is_const() && (x.is_const() || is(x)),
            Expr::IsNull(x, _) => is(x),
            Expr::Col(..) | Expr::Case(..) | Expr::Coalesce(_) => is(e),
            _ => false,
        }
    }
    let mut found = None;
    if go(e, &mut found) { found } else { None }
}

/// 条件が偽でないなら、NULL でない値がこの中に限られるような候補
pub(super) fn listed(e: &Expr) -> Option<(&Expr, Vec<Expr>)> {
    match e {
        Expr::In(x, l, false) if !x.is_const() && l.iter().all(Expr::is_const) => Some((x, l.clone())),
        Expr::Bin(BinOp::Eq, a, b) if b.is_const() && !a.is_const() => Some((a, vec![(**b).clone()])),
        Expr::Bin(BinOp::Eq, a, b) if a.is_const() && !b.is_const() => Some((b, vec![(**a).clone()])),
        Expr::IsNull(x, false) => Some((x, vec![])),
        Expr::Bin(BinOp::Or, a, b) => {
            let ((x, mut v), (y, w)) = (listed(a)?, listed(b)?);
            v.extend(w);
            (x == y).then_some((x, v))
        }
        _ => None,
    }
}

pub(super) fn same(a: &Expr, b: &Expr) -> bool {
    a == b || compare_constants(BinOp::Eq, a, b) == Some(true)
}

/// NULL でない値の候補と、その前提
pub(super) type Domain = (Vec<Expr>, Deps);

/// どちらかの候補に入る値。片方でもわからなければ None
pub(super) fn join(a: Option<Domain>, b: Option<Domain>) -> Option<Domain> {
    let ((mut v, d), (w, e)) = (a?, b?);
    for x in w {
        if !v.iter().any(|y| same(&x, y)) {
            v.push(x);
        }
    }
    Some((v, &d | &e))
}

/// 両方の候補に入る値だけにする。狭くなったときだけ相手の前提に頼る
pub(super) fn narrow(d: &mut Option<Domain>, values: &[Expr], deps: &Deps) {
    match d {
        None => *d = Some((values.to_vec(), deps.clone())),
        Some((v, used)) => {
            let n = v.len();
            v.retain(|x| values.iter().any(|y| same(x, y)));
            if v.len() < n {
                used.extend(deps.iter().copied());
            }
        }
    }
}

fn with_value(cond: &Expr, subject: &Expr, value: &Expr) -> Option<Option<bool>> {
    constant_truth(&cond.replace(&|x| (x == subject).then(|| value.clone())))
}

impl<'a> Prover<'a> {
    /// `e` が NULL でないときの値の候補。わからなければ None
    pub(super) fn domain(&self, e: &Expr) -> Option<Domain> {
        let ty = self.ty(e);
        if ty == Some(Type::Float) {
            return None;
        }
        let union = |parts: Vec<Option<Domain>>| parts.into_iter().fold(Some((vec![], Deps::new())), join);
        let mut out: Option<Domain> = match e {
            e if e.is_const() => return Some((vec![e.clone()], Deps::new())),
            Expr::Null => return Some((vec![], Deps::new())),
            Expr::Col(t, c) => self.facts[*t].cols[*c].domain.clone(),
            Expr::Case(whens, els) => {
                let (branches, deps) = self.reachable(whens, els);
                let mut parts: Vec<_> = branches
                    .iter()
                    .map(|(v, p)| v.map_or(Some((vec![], Deps::new())), |v| p.domain(v)))
                    .collect();
                parts.push(Some((vec![], deps)));
                union(parts)
            }
            Expr::Coalesce(l) => union(l.iter().map(|x| self.domain(x)).collect()),
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.domain(a),
            _ => None,
        };
        if out.is_none() && ty == Some(Type::Bool) {
            out = Some((vec![Expr::Bool(true), Expr::Bool(false)], Deps::new()));
        }
        if out.is_none() && ty == Some(Type::Int) {
            let r = self.range(e);
            out = r.integers(MAX_INTEGERS).map(|v| (v, r.deps));
        }
        for (cond, is_true, deps) in &self.truths {
            if *is_true
                && let Some((x, values)) = listed(cond)
                && x == e
            {
                narrow(&mut out, &values, deps);
            }
        }
        if let Some((values, used)) = &mut out {
            for (cond, is_true, deps) in &self.truths {
                if subject(cond) != Some(e) {
                    continue;
                }
                let n = values.len();
                values.retain(|v| with_value(cond, e, v).is_none_or(|r| (r == Some(true)) == *is_true));
                if values.len() < n {
                    used.extend(deps.iter().copied());
                }
            }
        }
        out
    }

    /// 候補を1つずつ当てはめて、条件がとりうる値を絞る
    pub(super) fn truth_by_values(&self, cond: &Expr, out: &mut Truth) {
        let Some(x) = subject(cond) else { return };
        let Some((mut values, mut deps)) = self.domain(x) else { return };
        match self.non_null(x) {
            Some(d) => deps.extend(d),
            None => values.push(Expr::Null),
        }
        let (mut t, mut f, mut n) = (false, false, false);
        for v in &values {
            match with_value(cond, x, v) {
                Some(Some(true)) => t = true,
                Some(Some(false)) => f = true,
                Some(None) => n = true,
                None => return,
            }
        }
        if (out.t && !t) || (out.f && !f) || (out.n && !n) {
            out.t &= t;
            out.f &= f;
            out.n &= n;
            out.deps.extend(deps);
        }
    }

    /// else のない `case` のうち、どの条件にも当てはまらない行がありうるもの。(case, 説明)
    pub(super) fn gaps(&self, e: &Expr, out: &mut Vec<(Expr, Vec<String>)>) {
        let Expr::Case(whens, els) = e else {
            return e.children().into_iter().for_each(|c| self.gaps(c, out));
        };
        let mut rest = self.clone();
        for (cond, value) in whens {
            rest.gaps(cond, out);
            let truth = rest.truth(cond);
            if truth.t {
                let mut here = rest.clone();
                here.assume(cond, &Deps::new());
                here.gaps(value, out);
            }
            if truth.certain() {
                return;
            }
            rest.assume_not_true(cond, &Deps::new());
        }
        if let Some(els) = els {
            return rest.gaps(els, out);
        }
        if out.iter().any(|(x, _)| x == e) {
            return;
        }
        let mut subjects: Vec<&Expr> = vec![];
        for x in whens.iter().filter_map(|(c, _)| subject(c)) {
            if !subjects.contains(&x) {
                subjects.push(x);
            }
        }
        // 1つの式だけで分けているときは、漏れている値を具体的に示す
        let notes = match subjects[..] {
            [x] if whens.iter().all(|(c, _)| subject(c).is_some()) => {
                let show = self.p.show(self.q, x);
                let mut v = vec![];
                match rest.domain(x) {
                    Some((values, _)) if !values.is_empty() => {
                        let all: Vec<_> = values.iter().map(|v| self.p.show(self.q, v)).collect();
                        v.push(format!("no condition matches when `{show}` is {}", all.join(" or ")));
                    }
                    Some(_) => {}
                    None => v.push(format!("no condition matches for some values of `{show}`")),
                }
                if rest.non_null(x).is_none() {
                    v.push(format!("no condition matches when `{show}` is NULL"));
                }
                v
            }
            _ => vec!["there may be rows that match no condition".into()],
        };
        out.push((e.clone(), notes));
    }
}

/// 結果が NULL になる、`case` の漏れ
#[derive(Debug, Clone, PartialEq)]
pub struct Gap {
    pub rel: RelId,
    /// 出力の列の `case` なら、その列
    pub column: Option<usize>,
    pub notes: Vec<String>,
}

pub(super) fn find_gaps(p: &Program, id: RelId, q: &Query, facts: &[Facts]) -> Vec<Gap> {
    let mut found: Vec<(Expr, Vec<String>)> = vec![];
    let mut out = vec![];
    let after = Prover::new(p, q, facts, None, Fault::None);
    // ON と WHERE は、行を絞る前に計算される
    let before = Prover::unfiltered(p, q, facts);
    let mut look = |prover: &Prover, e: &Expr, column: Option<usize>| {
        let n = found.len();
        prover.gaps(e, &mut found);
        out.extend(found[n..].iter().map(|(_, notes)| Gap {
            rel: id,
            column,
            notes: notes.clone(),
        }));
    };
    q.items.iter().enumerate().for_each(|(i, e)| look(&after, e, Some(i)));
    q.group_by.iter().chain(&q.having).for_each(|e| look(&after, e, None));
    q.tables
        .iter()
        .filter_map(|t| t.on.as_ref())
        .chain(&q.where_)
        .for_each(|e| look(&before, e, None));
    out
}
