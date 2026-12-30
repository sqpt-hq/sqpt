//! `union` でつないだ結果の証明。
//!
//! 1行ごとの契約は、つなぐ SELECT のすべてで成り立てばよい。
//! grain は、それぞれの SELECT の中で行が決まることに加えて、別の SELECT の行と重ならないことが必要になる。

use super::*;

pub(super) struct Union<'a> {
    p: &'a Program,
    cols: &'a [Col],
    all: bool,
    fault: Fault,
    provers: Vec<Prover<'a>>,
    /// つなぐ SELECT ごとの事実
    facts: Vec<&'a Facts>,
}

impl<'a> Union<'a> {
    pub fn new(p: &'a Program, r: RelId, facts: &'a [Facts], product_scale: Option<u32>, fault: Fault) -> Option<Self> {
        let (parts, all) = p.rels[r].union()?;
        let prover = |x: &RelId| Prover::new(p, p.rels[*x].query().expect("SELECT"), facts, product_scale, fault);
        Some(Union {
            p,
            cols: &p.rels[r].cols,
            all,
            fault,
            provers: parts.iter().map(prover).collect(),
            facts: parts.iter().map(|x| &facts[*x]).collect(),
        })
    }

    pub fn derived(&self) -> Facts {
        let every = |f: &dyn Fn(&Facts) -> Option<Deps>| self.facts.iter().try_fold(Deps::new(), |d, x| Some(&d | &f(x)?));
        let column = |i: usize| {
            let parts = || self.facts.iter().map(|f| &f.cols[i]);
            // 浮動小数の列に decimal の値をつなぐと、値が変換で変わりうる
            let float = self.cols[i].ty == Type::Float;
            ColFacts {
                not_null: every(&|f| f.cols[i].not_null.clone()),
                domain: if float {
                    None
                } else {
                    parts().map(|c| c.domain.clone()).reduce(values::join).flatten()
                },
                range: if float {
                    Range::any()
                } else {
                    parts().map(|c| c.range.clone()).reduce(Range::hull).expect("two or more")
                },
                totals: vec![],
            }
        };
        Facts {
            rows: vec![],
            grains: vec![],
            cols: (0..self.cols.len()).map(column).collect(),
            stable: every(&|f| f.stable.clone()),
        }
    }

    /// `a` の SELECT の値の候補が、`b` の SELECT の値になりえないか
    fn excluded(&self, c: usize, a: usize, b: usize) -> Option<Deps> {
        let (a, b) = (&self.provers[a], &self.provers[b]);
        let (values, mut deps) = a.domain(&a.q.items[c])?;
        for v in values {
            let equal = Expr::Bin(BinOp::Eq, Box::new(b.q.items[c].clone()), Box::new(v));
            let truth = b.truth(&equal);
            if truth.t {
                return None;
            }
            deps.extend(truth.deps);
        }
        Some(deps)
    }

    /// 2つの SELECT で、列の値が同じになることがないか
    fn apart(&self, c: usize, a: usize, b: usize) -> Option<Deps> {
        if self.cols[c].ty == Type::Float {
            return None;
        }
        let (p, q) = (&self.provers[a], &self.provers[b]);
        let (x, y) = (&p.q.items[c], &q.q.items[c]);
        let (r, s) = (p.range(x), q.range(y));
        let before = |r: &Range, s: &Range| matches!((r.hi, s.lo), (Some((h, m)), Some((l, n))) if h < l || (h == l && (m || n)));
        let ranges = (r.empty || s.empty || before(&r, &s) || before(&s, &r)).then(|| &r.deps | &s.deps);
        let values = better(better(self.excluded(c, a, b), self.excluded(c, b, a)), ranges)?;
        // grain では、NULL どうしも同じ値とみなす
        let one_not_null = match better(p.non_null(x), q.non_null(y)) {
            None if self.fault == Fault::UnionOverlapIgnoresNull => Deps::new(),
            d => d?,
        };
        Some(&values | &one_not_null)
    }

    pub fn grain(&self, cols: &[usize]) -> Result<Deps, Vec<String>> {
        // 重複を除いた結果では、すべての列の組が行を決める
        if !self.all && (0..self.cols.len()).all(|c| cols.contains(&c)) {
            return Ok(Deps::new());
        }
        let mut deps = Deps::new();
        let mut why = vec![];
        for (k, p) in self.provers.iter().enumerate() {
            // 重複を除くなら、出力の列がすべて決まるだけでもよい
            let outputs = if self.all { None } else { p.decides_outputs(cols) };
            match better(p.grain(cols), outputs) {
                Some(d) => deps.extend(d),
                None => why.extend(self.in_part(k, p.grain_reasons(cols))),
            }
        }
        let names = cols.iter().map(|c| self.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ");
        let mut overlap = false;
        for b in 1..self.provers.len() {
            for a in 0..b {
                match cols.iter().filter_map(|c| self.apart(*c, a, b)).min_by_key(Deps::len) {
                    Some(d) => deps.extend(d),
                    None if self.fault == Fault::UnionIgnoresOverlap => {}
                    None => {
                        overlap = true;
                        why.push(format!(
                            "SELECT {} and SELECT {} may return rows with the same {names}",
                            a + 1,
                            b + 1
                        ));
                    }
                }
            }
        }
        if overlap {
            why.push(
                "to tell them apart, add a column that shows which SELECT a row comes from (a different constant in each SELECT, such as `'store' as channel`), and include it in the grain"
                    .into(),
            );
        }
        if why.is_empty() { Ok(deps) } else { Err(why) }
    }

    fn in_part(&self, k: usize, why: Vec<String>) -> Vec<String> {
        why.into_iter().map(|w| format!("SELECT {}: {w}", k + 1)).collect()
    }

    /// 浮動小数の列に、ほかの型の値をつないでいるか。つなぐと値が変わりうるので、大小を元の値で確かめられない
    fn converted(&self, c: usize) -> bool {
        self.cols[c].ty == Type::Float
            && self.provers.iter().any(|p| {
                let e = &p.q.items[c];
                *e != Expr::Null && p.ty(e) != Some(Type::Float)
            })
    }

    pub fn claim(&self, kind: &ClaimKind) -> Outcome {
        match kind {
            ClaimKind::Grain(g) => return self.grain(g).map_or_else(Outcome::Unproven, Outcome::Proven),
            ClaimKind::SumEq(_, t, _) => {
                return Outcome::Unproven(vec![format!(
                    "the total of a union cannot be compared with the total of `{}` alone",
                    self.p.rels[*t].name
                )]);
            }
            _ => {}
        }
        let target = if let ClaimKind::Implies(_, k) = kind { k } else { kind };
        let mut used: Vec<Expr> = kind.when().cloned().into_iter().collect();
        if !matches!(target, ClaimKind::NotNull(_)) {
            used.extend(target.row_condition());
        }
        if let Some((_, c)) = used.iter().flat_map(Expr::columns).find(|(_, c)| self.converted(*c)) {
            return Outcome::Unproven(vec![format!(
                "the union converts some values of column `{}` to floating point, so sqpt does not prove conditions on its values",
                self.cols[c].name
            )]);
        }
        let mut deps = Deps::new();
        let mut why = vec![];
        let checked = if self.fault == Fault::UnionFirstOnly {
            1
        } else {
            self.provers.len()
        };
        for (k, p) in self.provers.iter().enumerate().take(checked) {
            match p.claim(kind) {
                Outcome::Proven(d) => deps.extend(d),
                Outcome::Unproven(w) => why.extend(self.in_part(k, w)),
                Outcome::Tested => unreachable!("removed before the call"),
            }
        }
        if why.is_empty() {
            Outcome::Proven(deps)
        } else {
            Outcome::Unproven(why)
        }
    }
}
