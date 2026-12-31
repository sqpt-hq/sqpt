//! 証明器。
//!
//! 最重要の性質は健全性: 「証明済み」とした契約は、前提を満たすどのデータでも破れてはならない。
//! 迷ったら未証明にする。前提にしてよいのは、source の宣言、証明済みの契約、`tested` の契約だけ。

mod explain;
mod rows;
mod union;
mod values;
mod window;

use crate::eval::compare_constants;
use crate::ir::*;
use sqpt_syntax::ast::{AggFunc, BinOp, JoinKind, Type};
use sqpt_syntax::{Dec, Round};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub use explain::{Explanation, Fanout, Fix, Unit, explain};
use values::Domain;
pub use values::Gap;
pub use window::Tie;

/// 証明が頼っている `tested` の契約（表, 契約の番号）。空なら無条件の証明。
pub type Deps = BTreeSet<(RelId, usize)>;

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Proven(Deps),
    /// `tested`: 実行時テストに回す
    Tested,
    /// 未証明。理由つき
    Unproven(Vec<String>),
}

/// 壊す試験で証明器に入れる誤り。通常は `None`。
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    /// LEFT JOIN の ON の等式を INNER JOIN と同じ双方向の従属関係にする
    LeftOnAsInner,
    /// LEFT JOIN の右側の NOT NULL をそのまま使う
    LeftKeepsNotNull,
    /// LEFT JOIN の右側の grain を、NULL の実在行を考えずに使う
    LeftGrainIgnoresNull,
    /// ON の等式が右側の grain の一部しか含まなくてもよいとする
    LeftPartialGrain,
    /// ON の等式に現れる左側の列だけで右側の行が決まるとする
    LeftOnlyEquatedColumns,
    /// `b.id = b.k` のような右側同士の等式も数える
    LeftRightToRight,
    /// `or` の中の等式を使う
    EqualityInsideOr,
    /// GROUP BY のキーが1つでも決まればよいとする
    AnyGroupKey,
    /// DISTINCT の出力が1つでも決まればよいとする
    AnyDistinctColumn,
    /// sum の下限を負でも引き継ぐ
    SumKeepsNegativeBound,
    /// GROUP BY のない集計も NOT NULL とする
    GlobalAggregateNotNull,
    /// count の下限を常に1とする
    CountAtLeastOne,
    /// else のない case も NOT NULL とする
    CaseIgnoresMissingElse,
    /// 合計の保存で WHERE / HAVING を無視する
    SumIgnoresFilter,
    /// 合計の保存で INNER JOIN を無視する
    SumIgnoresInnerJoin,
    /// 合計の保存で LEFT JOIN による行の増加を無視する
    SumIgnoresFanout,
    /// 合計の保存で DISTINCT を無視する
    SumIgnoresDistinct,
    /// decimal 同士の積が丸められることを無視する
    IgnoresRounding,
    /// 前の分岐の条件が真でないことを、偽とみなす（NULL を忘れる）
    NotTrueMeansFalse,
    /// LEFT JOIN の右側にも、上流の1行ごとの契約を当てはめる
    LeftKeepsRowContracts,
    /// case と coalesce の最初の分岐だけを確かめる
    FirstBranchOnly,
    /// GROUP BY のキーの式の中の分岐を、グループ全体で共通とみなす
    SplitsGroupKeys,
    /// 比較の契約で NULL を合格とみなす
    ComparisonIgnoresNull,
    /// `case` の条件が候補をすべて含んでいれば、NULL の行も含めて漏れがないとみなす
    CoverageIgnoresNull,
    /// PARTITION BY のキーを見ずに、番号だけで行が決まるとする
    RowNumberIgnoresPartition,
    /// 番号を、参照する列だけから決まる値とみなす（同点の行を忘れる）
    RowNumberIgnoresTies,
    /// union でつなぐ SELECT どうしに、同じキーの行がないとみなす
    UnionIgnoresOverlap,
    /// union でつなぐ SELECT どうしのキーを比べるとき、両方が NULL になることを忘れる
    UnionOverlapIgnoresNull,
    /// union でつなぐ SELECT のうち、1つ目だけを確かめる
    UnionFirstOnly,
    /// 未証明の契約を後続の前提に使う
    UsesUnproven,
}

impl Proof {
    /// 同じデータなら、何度実行しても同じ結果になると、無条件に言えるか
    pub fn stable(&self, r: RelId) -> bool {
        self.facts[r].stable.as_ref().is_some_and(Deps::is_empty)
    }
}

impl Fault {
    pub const ALL: &[Fault] = &[
        Fault::LeftOnAsInner,
        Fault::LeftKeepsNotNull,
        Fault::LeftGrainIgnoresNull,
        Fault::LeftPartialGrain,
        Fault::LeftOnlyEquatedColumns,
        Fault::LeftRightToRight,
        Fault::EqualityInsideOr,
        Fault::AnyGroupKey,
        Fault::AnyDistinctColumn,
        Fault::SumKeepsNegativeBound,
        Fault::GlobalAggregateNotNull,
        Fault::CountAtLeastOne,
        Fault::CaseIgnoresMissingElse,
        Fault::SumIgnoresFilter,
        Fault::SumIgnoresInnerJoin,
        Fault::SumIgnoresFanout,
        Fault::SumIgnoresDistinct,
        Fault::IgnoresRounding,
        Fault::NotTrueMeansFalse,
        Fault::LeftKeepsRowContracts,
        Fault::FirstBranchOnly,
        Fault::SplitsGroupKeys,
        Fault::ComparisonIgnoresNull,
        Fault::CoverageIgnoresNull,
        Fault::RowNumberIgnoresPartition,
        Fault::RowNumberIgnoresTies,
        Fault::UnionIgnoresOverlap,
        Fault::UnionOverlapIgnoresNull,
        Fault::UnionFirstOnly,
        Fault::UsesUnproven,
    ];
}

// ---------------------------------------------------------------- 値の範囲

/// NULL でないときの値の範囲。境界の bool は「その値を含まない」。
#[derive(Debug, Clone, PartialEq)]
struct Range {
    lo: Option<(Dec, bool)>,
    hi: Option<(Dec, bool)>,
    /// 常に NULL（値がない）
    empty: bool,
    deps: Deps,
}

impl Range {
    fn any() -> Range {
        Range {
            lo: None,
            hi: None,
            empty: false,
            deps: Deps::new(),
        }
    }
    fn empty() -> Range {
        Range {
            empty: true,
            ..Range::any()
        }
    }
    fn point(v: Dec) -> Range {
        Range {
            lo: Some((v, false)),
            hi: Some((v, false)),
            ..Range::any()
        }
    }
    fn from_cmp(op: BinOp, v: Dec, int: bool) -> Range {
        // 整数なら x > 5 は x >= 6
        let int = int && v.is_int();
        let above = if int {
            v.add(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        let below = if int {
            v.sub(Dec::ONE).map(|v| (v, false))
        } else {
            Some((v, true))
        };
        match op {
            BinOp::Eq => Range::point(v),
            BinOp::Ge => Range {
                lo: Some((v, false)),
                ..Range::any()
            },
            BinOp::Le => Range {
                hi: Some((v, false)),
                ..Range::any()
            },
            BinOp::Gt => Range { lo: above, ..Range::any() },
            BinOp::Lt => Range { hi: below, ..Range::any() },
            _ => Range::any(),
        }
    }
    fn tighter_lo(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b > a, // 同じ値なら「含まない」方が狭い
        }
    }
    fn tighter_hi(a: Option<(Dec, bool)>, b: Option<(Dec, bool)>) -> bool {
        match (a, b) {
            (_, None) => false,
            (None, _) => true,
            (Some(a), Some(b)) => b.0 < a.0 || (b.0 == a.0 && b.1 && !a.1),
        }
    }
    /// 両方の範囲に入る。狭くなったときだけ相手の前提に頼る
    fn meet(&mut self, o: &Range) {
        let mut used = false;
        if Range::tighter_lo(self.lo, o.lo) {
            self.lo = o.lo;
            used = true;
        }
        if Range::tighter_hi(self.hi, o.hi) {
            self.hi = o.hi;
            used = true;
        }
        if used {
            self.deps.extend(o.deps.iter().copied());
        }
    }
    /// どちらかの範囲に入る
    fn hull(self, o: Range) -> Range {
        let deps = &self.deps | &o.deps;
        if self.empty {
            return Range { deps, ..o };
        }
        if o.empty {
            return Range { deps, ..self };
        }
        let lo = if self.lo.is_none() || o.lo.is_none() || Range::tighter_lo(self.lo, o.lo) {
            self.lo.and(o.lo).and(self.lo)
        } else {
            o.lo
        };
        let hi = if self.hi.is_none() || o.hi.is_none() || Range::tighter_hi(self.hi, o.hi) {
            self.hi.and(o.hi).and(self.hi)
        } else {
            o.hi
        };
        Range {
            lo,
            hi,
            empty: false,
            deps,
        }
    }
    fn neg(self) -> Range {
        let f = |b: Option<(Dec, bool)>| b.and_then(|(v, s)| Some((v.neg()?, s)));
        Range {
            lo: f(self.hi),
            hi: f(self.lo),
            ..self
        }
    }
    fn add(self, o: Range) -> Range {
        let f = |a: Option<(Dec, bool)>, b: Option<(Dec, bool)>| Some((a?.0.add(b?.0)?, a?.1 || b?.1));
        Range {
            lo: f(self.lo, o.lo),
            hi: f(self.hi, o.hi),
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
        }
    }
    fn mul(self, o: Range) -> Range {
        // 端どうしの積の最小と最大。無限大は符号で表す（0 × 無限大 は 0）
        #[derive(PartialEq, PartialOrd, Clone, Copy)]
        enum X {
            NegInf,
            Fin(Dec),
            PosInf,
        }
        let sign = |x: X| match x {
            X::NegInf => -1,
            X::PosInf => 1,
            X::Fin(d) => (d > Dec::ZERO) as i32 - (d < Dec::ZERO) as i32,
        };
        let times = |a: X, b: X| match (a, b) {
            (X::Fin(a), X::Fin(b)) => a.mul(b).map(X::Fin),
            _ => Some(match sign(a) * sign(b) {
                0 => X::Fin(Dec::ZERO),
                1 => X::PosInf,
                _ => X::NegInf,
            }),
        };
        let ends = |r: &Range| (r.lo.map_or(X::NegInf, |b| X::Fin(b.0)), r.hi.map_or(X::PosInf, |b| X::Fin(b.0)));
        let ((a, b), (c, d)) = (ends(&self), ends(&o));
        let mut out = Range {
            empty: self.empty || o.empty,
            deps: &self.deps | &o.deps,
            ..Range::any()
        };
        let products: Option<Vec<X>> = [times(a, c), times(a, d), times(b, c), times(b, d)].into_iter().collect();
        if let Some(p) = products {
            let min = p.iter().copied().fold(X::PosInf, |m, x| if x < m { x } else { m });
            let max = p.iter().copied().fold(X::NegInf, |m, x| if x > m { x } else { m });
            if let X::Fin(v) = min {
                out.lo = Some((v, false));
            }
            if let X::Fin(v) = max {
                out.hi = Some((v, false));
            }
        }
        out
    }
    /// 値を小数 `scale` 桁に丸めた後の範囲。丸め方が何であっても、値の大小は入れ替わらず、
    /// その桁で表せる値は変わらない。だから境界を外側の表せる値に広げれば足りる
    fn rounded(mut self, scale: u32) -> Range {
        let widen = |b: (Dec, bool), mode| {
            let v = b.0.round(scale, mode);
            // 境界を含まなくても、丸めると境界に届くことがある
            (v, false)
        };
        self.lo = self.lo.map(|b| widen(b, Round::Floor));
        self.hi = self.hi.map(|b| widen(b, Round::Ceil));
        self
    }
    /// 含まれる整数をすべて並べる。`max` 個を超えるか、限りがなければ None
    fn integers(&self, max: usize) -> Option<Vec<Expr>> {
        let ((lo, a), (hi, b)) = (self.lo?, self.hi?);
        let mut out = vec![];
        let mut x = lo.round(0, Round::Ceil);
        while x < hi || (x == hi && !b) {
            if !(a && x == lo) {
                out.push(Expr::Num { value: x, decimal: false });
            }
            x = x.add(Dec::ONE)?;
            if out.len() > max {
                return None;
            }
        }
        Some(out)
    }
    fn implies(&self, op: BinOp, v: Dec) -> bool {
        let ge = self.lo.is_some_and(|(x, _)| x >= v);
        let gt = self.lo.is_some_and(|(x, s)| x > v || (x == v && s));
        let le = self.hi.is_some_and(|(x, _)| x <= v);
        let lt = self.hi.is_some_and(|(x, s)| x < v || (x == v && s));
        self.empty
            || match op {
                BinOp::Ge => ge,
                BinOp::Gt => gt,
                BinOp::Le => le,
                BinOp::Lt => lt,
                BinOp::Eq => ge && le,
                _ => false,
            }
    }
}

// ---------------------------------------------------------------- 表について使ってよい事実

/// 後続の証明で前提にしてよい、表の性質
#[derive(Debug, Clone, Default)]
struct Facts {
    /// すべての行で成り立つ条件。(`implies` の左側, 真である条件, 前提)。列は `Col(0, 列番号)`
    rows: Vec<(Option<Expr>, Expr, Deps)>,
    grains: Vec<(Vec<usize>, Deps)>,
    cols: Vec<ColFacts>,
    /// 同じデータなら、何度実行しても同じ結果になるか（浮動小数の丸め誤差は除く）
    stable: Option<Deps>,
}

#[derive(Debug, Clone)]
struct ColFacts {
    not_null: Option<Deps>,
    /// NULL でないときの値の候補
    domain: Option<Domain>,
    range: Range,
    /// この列の合計と等しい、参照元の列の合計
    totals: Vec<((RelId, usize), Deps)>,
}

/// 短い方（頼る前提が少ない方）を選ぶ
fn better(a: Option<Deps>, b: Option<Deps>) -> Option<Deps> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.len() < a.len() { b } else { a }),
        (a, b) => a.or(b),
    }
}

// ---------------------------------------------------------------- 関数従属性

/// 従属関係に現れる属性
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Attr {
    Col(usize, usize),
    /// 表の行そのもの
    Row(usize),
    /// GROUP BY のキー
    Key(usize),
    /// 出力の列の `row_number()` の、PARTITION BY のキー
    Part(usize, usize),
    /// 出力の列
    Out(usize),
}

struct Fd {
    from: Vec<Attr>,
    to: Attr,
    deps: Deps,
}

type Closure = HashMap<Attr, Deps>;
/// 合計が等しい参照元の列と、その根拠
type Totals = Vec<((RelId, usize), Deps)>;

fn closure(start: impl IntoIterator<Item = Attr>, fds: &[Fd]) -> Closure {
    let mut c: Closure = start.into_iter().map(|a| (a, Deps::new())).collect();
    // 無条件の規則を先に使い切り、`tested` に頼るのは必要なときだけにする
    for conditional in [false, true] {
        let mut changed = true;
        while changed {
            changed = false;
            for fd in fds.iter().filter(|f| conditional || f.deps.is_empty()) {
                if !c.contains_key(&fd.to) && fd.from.iter().all(|a| c.contains_key(a)) {
                    let deps = fd.from.iter().fold(fd.deps.clone(), |d, a| &d | &c[a]);
                    c.insert(fd.to.clone(), deps);
                    changed = true;
                }
            }
        }
    }
    c
}

/// 条件が真のときに NULL でありえない部分式
fn non_null_if_true(e: &Expr) -> HashSet<Expr> {
    match e {
        Expr::Bin(BinOp::And, a, b) => &non_null_if_true(a) | &non_null_if_true(b),
        Expr::Bin(BinOp::Or, a, b) => &non_null_if_true(a) & &non_null_if_true(b),
        Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
        Expr::IsNull(x, true) => strict(x),
        Expr::In(x, ..) => strict(x),
        Expr::Between(x, a, b, false) => &(&strict(x) | &strict(a)) | &strict(b),
        Expr::Between(x, _, _, true) => strict(x),
        Expr::Not(x) => match &**x {
            Expr::Bin(op, a, b) if op.is_comparison() => &strict(a) | &strict(b),
            Expr::In(x, ..) | Expr::Between(x, ..) => strict(x),
            Expr::IsNull(x, false) => strict(x),
            x @ Expr::Col(..) => strict(x),
            _ => HashSet::new(),
        },
        Expr::Col(..) => strict(e),
        _ => HashSet::new(),
    }
}

/// `e` が NULL でなければ NULL でない部分式（`e` 自身を含む）
fn strict(e: &Expr) -> HashSet<Expr> {
    let mut s = match e {
        Expr::Neg(x) => strict(x),
        Expr::Bin(op, a, b) if op.is_arith() => &strict(a) | &strict(b),
        _ => HashSet::new(),
    };
    s.insert(e.clone());
    s
}

// ---------------------------------------------------------------- クエリの証明

#[derive(Clone)]
struct Prover<'a> {
    p: &'a Program,
    q: &'a Query,
    facts: Vec<&'a Facts>,
    /// decimal 同士の積が丸められる桁（方言による）
    product_scale: Option<u32>,
    fault: Fault,
    /// ここから下は、WHERE / INNER JOIN / HAVING、上流の契約、場合分けの仮定からわかること。
    /// NULL でない式
    not_null: HashMap<Expr, Deps>,
    /// 必ず NULL の式
    nulls: HashMap<Expr, Deps>,
    /// 式の範囲
    ranges: Vec<(Expr, Range)>,
    /// 値が1つに決まっている式
    values: HashMap<Expr, (Expr, Deps)>,
    /// 真である条件と、真ではない条件
    truths: Vec<(Expr, bool, Deps)>,
    fds: Rc<Vec<Fd>>,
}

impl<'a> Prover<'a> {
    fn new(p: &'a Program, q: &'a Query, all: &'a [Facts], product_scale: Option<u32>, fault: Fault) -> Self {
        let mut s = Prover::unfiltered(p, q, all);
        s.product_scale = product_scale;
        s.fault = fault;
        for e in s.row_conditions().into_iter().chain(&q.having) {
            s.assume(e, &Deps::new());
        }
        s.apply_upstream();
        s.apply_upstream();
        s.collect_fds();
        s
    }

    /// 結合や WHERE で行を絞る前の、参照先の表からわかることだけを使う
    fn unfiltered(p: &'a Program, q: &'a Query, all: &'a [Facts]) -> Self {
        Prover {
            p,
            q,
            facts: q.tables.iter().map(|t| &all[t.rel]).collect(),
            product_scale: None,
            fault: Fault::None,
            not_null: HashMap::new(),
            nulls: HashMap::new(),
            ranges: vec![],
            values: HashMap::new(),
            truths: vec![],
            fds: Rc::new(vec![]),
        }
    }

    fn ty(&self, e: &Expr) -> Option<Type> {
        e.ty(&self.p.query_col_ty(self.q))
    }

    fn is_left(&self, t: usize) -> bool {
        self.q.tables[t].join == Some(JoinKind::Left)
    }

    /// 残ったすべての行で真になる条件（LEFT JOIN の ON は含まない）
    fn row_conditions(&self) -> Vec<&'a Expr> {
        let q = self.q;
        q.tables
            .iter()
            .filter(|t| t.join != Some(JoinKind::Left))
            .filter_map(|t| t.on.as_ref())
            .chain(&q.where_)
            .flat_map(Expr::conjuncts)
            .collect()
    }

    /// 等式の両辺が、従属関係に使えるほど確かに「同じ値」になるか
    fn exact(&self, a: &Expr, b: &Expr) -> bool {
        let (t, u) = (self.ty(a), self.ty(b));
        t.is_some() && t == u && t != Some(Type::Float)
    }

    fn collect_fds(&mut self) {
        let mut fds = vec![];
        let mut fd = |from: Vec<Attr>, to: Attr, deps: Deps| fds.push(Fd { from, to, deps });
        let col = |e: &Expr| if let Expr::Col(t, c) = e { Some(Attr::Col(*t, *c)) } else { None };

        // 残ったすべての行で成り立つ等式
        let mut equalities: Vec<&Expr> = self.row_conditions();
        if self.fault == Fault::LeftOnAsInner {
            equalities.extend(self.q.tables.iter().filter_map(|t| t.on.as_ref()).flat_map(Expr::conjuncts));
        }
        if self.fault == Fault::EqualityInsideOr {
            let ors: Vec<&Expr> = equalities
                .iter()
                .filter(|e| matches!(e, Expr::Bin(BinOp::Or, ..)))
                .flat_map(|e| e.children())
                .collect();
            equalities.extend(ors);
        }
        for e in equalities {
            let Expr::Bin(BinOp::Eq, a, b) = e else { continue };
            if !self.exact(a, b) {
                continue;
            }
            match (col(a), col(b)) {
                (Some(x), Some(y)) => {
                    fd(vec![x.clone()], y.clone(), Deps::new());
                    fd(vec![y], x, Deps::new());
                }
                (Some(x), None) if b.is_const() => fd(vec![], x, Deps::new()),
                (None, Some(y)) if a.is_const() => fd(vec![], y, Deps::new()),
                _ => {}
            }
        }

        for (t, table) in self.q.tables.iter().enumerate() {
            for c in 0..self.facts[t].cols.len() {
                fd(vec![Attr::Row(t)], Attr::Col(t, c), Deps::new());
            }
            let on = if self.is_left(t) { table.on.as_ref() } else { None };
            for (grain, deps) in &self.facts[t].grains {
                let key: Vec<Attr> = grain.iter().map(|c| Attr::Col(t, *c)).collect();
                let Some(on) = on else {
                    fd(key, Attr::Row(t), deps.clone());
                    continue;
                };
                // LEFT JOIN: 「相手がない行」は全列 NULL。grain が NULL の実在行と区別できるときだけ使う
                let equated = |c: usize| {
                    on.conjuncts().iter().any(|e| match e {
                        Expr::Bin(BinOp::Eq, a, b) => **a == Expr::Col(t, c) || **b == Expr::Col(t, c),
                        _ => false,
                    })
                };
                let not_null = grain.iter().find_map(|c| self.facts[t].cols[*c].not_null.clone());
                if grain.iter().any(|c| equated(*c)) || self.fault == Fault::LeftGrainIgnoresNull {
                    fd(key, Attr::Row(t), deps.clone());
                } else if let Some(d) = not_null {
                    fd(key, Attr::Row(t), deps | &d);
                }
                // 等式が grain をすべて「左側の列か定数」に結び付けていれば、左側から相手の行が決まる
                let pinned = |c: usize| {
                    on.conjuncts().iter().any(|e| {
                        let Expr::Bin(BinOp::Eq, a, b) = e else { return false };
                        let other = if **a == Expr::Col(t, c) {
                            b
                        } else if **b == Expr::Col(t, c) {
                            a
                        } else {
                            return false;
                        };
                        let outer = match &**other {
                            Expr::Col(u, _) => *u != t || self.fault == Fault::LeftRightToRight,
                            x => x.is_const(),
                        };
                        outer && self.exact(a, b)
                    })
                };
                let covered =
                    grain.iter().all(|c| pinned(*c)) || (self.fault == Fault::LeftPartialGrain && grain.iter().any(|c| pinned(*c)));
                if covered {
                    let mut from: Vec<Attr> = if self.fault == Fault::LeftOnlyEquatedColumns {
                        on.conjuncts()
                            .iter()
                            .filter(|e| matches!(e, Expr::Bin(BinOp::Eq, ..)))
                            .flat_map(|e| e.columns())
                            .map(|(u, c)| Attr::Col(u, c))
                            .collect()
                    } else {
                        on.columns().into_iter().map(|(u, c)| Attr::Col(u, c)).collect()
                    };
                    from.retain(|a| !matches!(a, Attr::Col(u, _) if *u == t));
                    fd(from, Attr::Row(t), deps.clone());
                }
            }
        }

        // 参照する列がすべて決まれば、計算した値も決まる
        let mut computed = |e: &Expr, to: Attr| {
            let cols = e.columns();
            let float = |(t, c): &(usize, usize)| self.p.rels[self.q.tables[*t].rel].cols[*c].ty == Type::Float;
            // 浮動小数は「等しい」とみなされる値が同じ計算結果になるとは限らない（0 と -0）
            let counted = matches!(e, Expr::RowNumber { .. }) && self.fault != Fault::RowNumberIgnoresTies;
            if !e.has_agg() && !counted && (matches!(e, Expr::Col(..)) || !cols.iter().any(float)) {
                fd(cols.into_iter().map(|(t, c)| Attr::Col(t, c)).collect(), to, Deps::new());
            }
        };
        for (i, k) in self.q.group_by.iter().enumerate() {
            computed(k, Attr::Key(i));
        }
        for (i, e) in self.q.items.iter().enumerate() {
            computed(e, Attr::Out(i));
            if let Expr::RowNumber { partition, .. } = e {
                partition.iter().enumerate().for_each(|(k, x)| computed(x, Attr::Part(i, k)));
            }
        }
        self.window_fds(&mut fds);
        for (i, e) in self.q.items.iter().enumerate() {
            if let Expr::Col(t, c) = e {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Col(*t, *c),
                    deps: Deps::new(),
                });
            }
            if let Some(k) = self.q.group_by.iter().position(|k| k == e) {
                fds.push(Fd {
                    from: vec![Attr::Out(i)],
                    to: Attr::Key(k),
                    deps: Deps::new(),
                });
                fds.push(Fd {
                    from: vec![Attr::Key(k)],
                    to: Attr::Out(i),
                    deps: Deps::new(),
                });
            }
        }
        self.fds = Rc::new(fds);
    }

    fn all(c: &Closure, want: impl IntoIterator<Item = Attr>) -> Option<Deps> {
        want.into_iter().try_fold(Deps::new(), |d, a| Some(&d | c.get(&a)?))
    }

    /// 4.1: 出力の列の組が、出力の行を決めるか
    fn grain(&self, cols: &[usize]) -> Option<Deps> {
        let q = self.q;
        if q.is_aggregate() && q.group_by.is_empty() {
            return Some(Deps::new()); // 高々1行
        }
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if self.fault == Fault::AnyGroupKey && (0..q.group_by.len()).any(|k| c.contains_key(&Attr::Key(k))) {
            return Some(Deps::new());
        }
        if self.fault == Fault::AnyDistinctColumn && q.distinct {
            return Some(Deps::new());
        }
        let rows = if q.group_by.is_empty() {
            Prover::all(&c, (0..q.tables.len()).map(Attr::Row))
        } else {
            Prover::all(&c, (0..q.group_by.len()).map(Attr::Key))
        };
        let distinct = if q.distinct {
            Prover::all(&c, (0..q.items.len()).map(Attr::Out))
        } else {
            None
        };
        better(rows, distinct)
    }

    /// 出力の列の組が、ほかの出力の列をすべて決めるか
    fn decides_outputs(&self, cols: &[usize]) -> Option<Deps> {
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        Prover::all(&c, (0..self.q.items.len()).map(Attr::Out))
    }

    fn grain_reasons(&self, cols: &[usize]) -> Vec<String> {
        let q = self.q;
        let c = closure(cols.iter().map(|i| Attr::Out(*i)), &self.fds);
        if !q.group_by.is_empty() {
            let missing: Vec<_> = (0..q.group_by.len())
                .filter(|k| !c.contains_key(&Attr::Key(*k)))
                .map(|k| self.p.show(q, &q.group_by[k]))
                .collect();
            return vec![format!(
                "the declared grain does not determine the GROUP BY keys: {}",
                missing.join(", ")
            )];
        }
        let mut out: Vec<String> = (0..q.tables.len())
            .filter(|t| !c.contains_key(&Attr::Row(*t)))
            .map(|t| {
                format!(
                    "the declared grain does not determine a single row of {} ({})",
                    self.label(t),
                    self.grain_text(t)
                )
            })
            .collect();
        if q.distinct {
            out.push("there is a DISTINCT, but the grain does not determine the other output columns".into());
        }
        out
    }

    /// 利用者に見せる表の名前
    fn label(&self, t: usize) -> String {
        let table = &self.q.tables[t];
        let name = &self.p.rels[table.rel].name;
        if *name == table.alias {
            format!("`{name}`")
        } else {
            format!("`{name}` (alias {})", table.alias)
        }
    }

    fn grain_text(&self, t: usize) -> String {
        let rel = &self.p.rels[self.q.tables[t].rel];
        match self.facts[t].grains.first() {
            Some((g, _)) => format!(
                "the grain of `{}` is {}",
                rel.name,
                g.iter().map(|c| rel.cols[*c].name.as_str()).collect::<Vec<_>>().join(", ")
            ),
            None => format!("the grain of `{}` is unknown or unproven", rel.name),
        }
    }

    /// 4.2: NULL でありえないか
    fn non_null(&self, e: &Expr) -> Option<Deps> {
        if let Some(d) = self.not_null.get(e) {
            return Some(d.clone());
        }
        let all = |es: Vec<&Expr>| es.into_iter().try_fold(Deps::new(), |d, x| Some(&d | &self.non_null(x)?));
        match e {
            Expr::Col(t, _) if self.is_left(*t) && self.fault != Fault::LeftKeepsNotNull => None,
            Expr::Col(t, c) => self.facts[*t].cols[*c].not_null.clone(),
            Expr::Num { .. } | Expr::Str(_) | Expr::Date(_) | Expr::Bool(_) | Expr::IsNull(..) => Some(Deps::new()),
            Expr::Null | Expr::Bin(BinOp::Div, ..) => None,
            Expr::Neg(_) | Expr::Not(_) | Expr::Bin(..) | Expr::In(..) | Expr::Between(..) => all(e.children()),
            Expr::Coalesce(l) => l.iter().fold(None, |d, x| better(d, self.non_null(x))),
            Expr::Case(w, els) => {
                let (values, deps) = self.reachable(w, els);
                values.into_iter().try_fold(deps, |d, (v, p)| match v {
                    Some(v) => Some(&d | &p.non_null(v)?),
                    None if self.fault == Fault::CaseIgnoresMissingElse => Some(d),
                    None => None,
                })
            }
            Expr::Agg(AggFunc::Count, ..) | Expr::RowNumber { .. } => Some(Deps::new()),
            // GROUP BY がなければ、0行のとき NULL になる
            Expr::Agg(..) if self.q.group_by.is_empty() && self.fault != Fault::GlobalAggregateNotNull => None,
            Expr::Agg(_, _, a) => self.non_null(a.as_ref()?),
        }
    }

    /// 4.3: NULL でないときの値の範囲
    fn range(&self, e: &Expr) -> Range {
        // 浮動小数は丸め誤差があるので範囲を主張しない
        if !matches!(self.ty(e), Some(Type::Int | Type::Decimal)) {
            return Range {
                empty: *e == Expr::Null,
                ..Range::any()
            };
        }
        let mut r = match e {
            Expr::Num { value, .. } => Range::point(*value),
            Expr::Col(t, c) => self.facts[*t].cols[*c].range.clone(),
            Expr::Neg(x) => self.range(x).neg(),
            Expr::Bin(BinOp::Add, a, b) => self.range(a).add(self.range(b)),
            Expr::Bin(BinOp::Sub, a, b) => self.range(a).add(self.range(b).neg()),
            Expr::Bin(BinOp::Mul, a, b) => {
                let r = self.range(a).mul(self.range(b));
                match self.product_scale {
                    Some(scale)
                        if self.fault != Fault::IgnoresRounding
                            && self.ty(a) == Some(Type::Decimal)
                            && self.ty(b) == Some(Type::Decimal) =>
                    {
                        r.rounded(scale)
                    }
                    _ => r,
                }
            }
            Expr::Coalesce(l) => l.iter().map(|x| self.range(x)).reduce(Range::hull).unwrap_or(Range::any()),
            Expr::Case(w, els) => {
                let (values, deps) = self.reachable(w, els);
                let mut r = values
                    .iter()
                    .filter_map(|(v, p)| Some(p.range((*v)?)))
                    .reduce(Range::hull)
                    .unwrap_or(Range::empty());
                r.deps.extend(deps);
                r
            }
            Expr::Agg(AggFunc::Count, _, a) => {
                // グループには1行以上ある。数える値が NULL でなければ1以上
                let one = if self.fault == Fault::CountAtLeastOne {
                    Some(Deps::new())
                } else if self.q.group_by.is_empty() {
                    None
                } else {
                    a.as_ref().map_or(Some(Deps::new()), |a| self.non_null(a))
                };
                let lo = if one.is_some() { Dec::ONE } else { Dec::ZERO };
                Range {
                    lo: Some((lo, false)),
                    deps: one.unwrap_or_default(),
                    ..Range::any()
                }
            }
            Expr::RowNumber { .. } => Range {
                lo: Some((Dec::ONE, false)),
                ..Range::any()
            },
            Expr::Agg(AggFunc::Min | AggFunc::Max, _, Some(a)) => self.range(a),
            Expr::Agg(AggFunc::Sum, _, Some(a)) => {
                let mut r = self.range(a);
                if self.fault != Fault::SumKeepsNegativeBound {
                    r.lo = r.lo.filter(|(v, _)| *v >= Dec::ZERO);
                }
                r.hi = r.hi.filter(|(v, _)| *v <= Dec::ZERO);
                r
            }
            _ => Range::any(),
        };
        for (x, known) in &self.ranges {
            if x == e {
                r.meet(known);
            }
        }
        r
    }

    /// 4.4: 出力の列の合計と等しい、参照元の列の合計
    fn totals(&self, i: usize) -> (Totals, Vec<String>) {
        let q = self.q;
        let mut why = vec![];
        let mut deps = Deps::new();
        let column = match &q.items[i] {
            Expr::Col(0, c) if q.group_by.is_empty() && !q.is_aggregate() => Some(*c),
            Expr::Agg(AggFunc::Sum, false, Some(a)) => match **a {
                Expr::Col(0, c) => Some(c),
                _ => None,
            },
            _ => None,
        };
        let head = self.label(0);
        if column.is_none() {
            why.push(format!(
                "`{}` is neither a column of {head}, the first table in FROM, nor the `sum` of one",
                self.p.show(q, &q.items[i])
            ));
        }
        if q.where_.is_some() && self.fault != Fault::SumIgnoresFilter {
            why.push("WHERE can remove rows, which changes the total".into());
        }
        if q.having.is_some() && self.fault != Fault::SumIgnoresFilter {
            why.push("HAVING can remove groups, which changes the total".into());
        }
        if q.distinct && self.fault != Fault::SumIgnoresDistinct {
            why.push("DISTINCT can merge equal rows, which changes the total".into());
        }
        let from_head = closure([Attr::Row(0)], &self.fds);
        for t in 1..q.tables.len() {
            let name = self.label(t);
            if !self.is_left(t) {
                if self.fault != Fault::SumIgnoresInnerJoin {
                    why.push(format!("the INNER / CROSS JOIN with {name} can remove or repeat rows of {head}"));
                }
            } else if let Some(d) = from_head.get(&Attr::Row(t)) {
                deps.extend(d.iter().copied());
            } else if self.fault != Fault::SumIgnoresFanout {
                why.push(format!(
                    "one row of {head} can match several rows of {name}, so its amount is counted more than once ({})",
                    self.grain_text(t)
                ));
            }
        }
        let Some(c) = column.filter(|_| why.is_empty()) else {
            return (vec![], why);
        };
        let mut v = vec![((q.tables[0].rel, c), deps.clone())];
        v.extend(self.facts[0].cols[c].totals.iter().map(|(k, d)| (*k, d | &deps)));
        (v, vec![])
    }

    fn derived(&self) -> Facts {
        let cols = (0..self.q.items.len())
            .map(|i| {
                let e = &self.q.items[i];
                ColFacts {
                    not_null: self.non_null(e),
                    domain: self.domain(e),
                    range: self.range(e),
                    totals: self.totals(i).0,
                }
            })
            .collect();
        Facts {
            rows: vec![],
            grains: vec![],
            cols,
            stable: self.stable(),
        }
    }

    fn claim(&self, kind: &ClaimKind) -> Outcome {
        let proven = |d: Option<Deps>, why: Vec<String>| d.map_or(Outcome::Unproven(why), Outcome::Proven);
        let row = |when, k| self.row_claim(when, k).map_or_else(Outcome::Unproven, Outcome::Proven);
        match kind {
            ClaimKind::Grain(g) => proven(self.grain(g), self.grain_reasons(g)),
            ClaimKind::NotNull(_) | ClaimKind::Cmp(..) | ClaimKind::NullOr(..) | ClaimKind::OneOf { .. } => row(None, kind),
            ClaimKind::Implies(a, k) => row(Some(a), k),
            ClaimKind::SumEq(i, t, j) => {
                let (v, mut why) = self.totals(*i);
                let d = v
                    .into_iter()
                    .filter(|(k, _)| *k == (*t, *j))
                    .map(|(_, d)| d)
                    .min_by_key(|d| d.len());
                if why.is_empty() {
                    why.push(format!(
                        "cannot confirm that the total of `{}.{}` reaches this query unchanged",
                        self.p.rels[*t].name, self.p.rels[*t].cols[*j].name
                    ));
                }
                proven(d, why)
            }
            ClaimKind::Row(_) => Outcome::Unproven(vec!["sqpt cannot prove contracts of this form".into()]),
        }
    }

    fn null_hint(&self, e: &Expr) -> String {
        match e {
            Expr::Col(t, _) if self.is_left(*t) => format!(" (when the LEFT JOIN finds no row in {})", self.label(*t)),
            Expr::Agg(..) if self.q.group_by.is_empty() => " (when there are 0 rows, because there is no GROUP BY)".into(),
            Expr::Bin(BinOp::Div, ..) => " (sqpt does not treat a division as NOT NULL)".into(),
            Expr::Case(_, None) => " (when no condition matches, because there is no else)".into(),
            _ => String::new(),
        }
    }
}

fn range_text(r: &Range) -> String {
    let mut v = vec![];
    if let Some((x, s)) = r.lo {
        v.push(format!("{} {x}", if s { ">" } else { ">=" }));
    }
    if let Some((x, s)) = r.hi {
        v.push(format!("{} {x}", if s { "<" } else { "<=" }));
    }
    if v.is_empty() {
        "unlimited".into()
    } else {
        format!("`{}`", v.join(" and "))
    }
}

// ---------------------------------------------------------------- 全体

/// 証明の結果。`outcomes[表][契約]`
#[derive(Debug, Clone)]
pub struct Proof {
    pub outcomes: Vec<Vec<Outcome>>,
    /// grain を書き忘れた表と、証明できる候補
    pub missing_grain: Vec<(RelId, Vec<Vec<usize>>)>,
    /// `case` の漏れ（警告）
    pub gaps: Vec<Gap>,
    /// 並び順が同点になりうる `row_number()`（警告）
    pub ties: Vec<Tie>,
    facts: Vec<Facts>,
}

pub fn prove(p: &Program) -> Proof {
    prove_with(p, None, Fault::None)
}

/// decimal 同士の積が小数 `product_scale` 桁に丸められる方言で証明する
pub fn prove_for(p: &Program, product_scale: Option<u32>) -> Proof {
    prove_with(p, product_scale, Fault::None)
}

#[doc(hidden)]
pub fn prove_with(p: &Program, product_scale: Option<u32>, fault: Fault) -> Proof {
    let mut proof = Proof {
        outcomes: vec![],
        missing_grain: vec![],
        gaps: vec![],
        ties: vec![],
        facts: vec![],
    };
    for (id, rel) in p.rels.iter().enumerate() {
        let mut numbered = vec![];
        let mut ties = vec![];
        let (mut facts, outcomes) = match &rel.kind {
            RelKind::Source {
                grain, not_null, checks, ..
            } => (source_facts(rel, grain, not_null, checks), vec![]),
            _ => {
                let claims = |claim: &dyn Fn(&ClaimKind) -> Outcome| {
                    let one = |c: &Claim| {
                        if c.tested.is_some() {
                            Outcome::Tested
                        } else {
                            repeatable(p, &proof.facts, &c.kind, claim(&c.kind))
                        }
                    };
                    rel.claims.iter().map(one).collect::<Vec<_>>()
                };
                if let Some(union) = union::Union::new(p, id, &proof.facts, product_scale, fault) {
                    (union.derived(), claims(&|k| union.claim(k)))
                } else {
                    let query = rel.query().expect("neither a source nor a union");
                    let prover = Prover::new(p, query, &proof.facts, product_scale, fault);
                    numbered = prover.window_grains();
                    ties = prover.ties(id);
                    (prover.derived(), claims(&|k| prover.claim(k)))
                }
            }
        };
        proof.ties.extend(ties);
        for (n, (c, o)) in rel.claims.iter().zip(&outcomes).enumerate() {
            // 未証明の契約は、後続の前提にしない
            let deps = match o {
                Outcome::Proven(d) => d.clone(),
                Outcome::Tested => Deps::from([(id, n)]),
                Outcome::Unproven(_) if fault == Fault::UsesUnproven => Deps::new(),
                Outcome::Unproven(_) => continue,
            };
            assume(rel, &mut facts, &c.kind, deps);
        }
        // 宣言した grain を先頭にして、番号からわかる grain も使えるようにする
        facts.grains.extend(numbered);
        if let Some(q) = rel.query() {
            proof.gaps.extend(values::find_gaps(p, id, q, &proof.facts));
        }
        proof.outcomes.push(outcomes);
        proof.facts.push(facts);
        if !rel.is_source() && !rel.is_part() && rel.grain_claim().is_none() {
            let c = grain_candidates(p, &proof, id);
            proof.missing_grain.push((id, c));
        }
    }
    proof
}

/// 合計の契約は、参照元の表を別に計算し直して比べる。計算のたびに結果が変わる表とは比べられない
fn repeatable(p: &Program, facts: &[Facts], kind: &ClaimKind, o: Outcome) -> Outcome {
    match (kind, o) {
        (ClaimKind::SumEq(_, t, _), Outcome::Proven(d)) => match &facts[*t].stable {
            Some(s) => Outcome::Proven(&d | s),
            None => Outcome::Unproven(vec![format!(
                "the result of `{}` can change on each run when the order of its `row_number()` has ties, so totals cannot be compared",
                p.rels[*t].name
            )]),
        },
        (_, o) => o,
    }
}

/// 証明済みか `tested` の契約を、後続の証明の前提に加える
fn assume(rel: &Rel, f: &mut Facts, kind: &ClaimKind, deps: Deps) {
    let mut range = |i: usize, op: BinOp, v: Dec| {
        if rel.cols[i].ty != Type::Float {
            let r = Range {
                deps: deps.clone(),
                ..Range::from_cmp(op, v, rel.cols[i].ty == Type::Int)
            };
            f.cols[i].range.meet(&r);
        }
    };
    match kind {
        ClaimKind::Grain(g) => return f.grains.push((g.clone(), deps)),
        ClaimKind::SumEq(i, t, j) => return f.cols[*i].totals.push(((*t, *j), deps)),
        // LEFT JOIN の右側でも、NULL でないときの範囲は使える
        ClaimKind::Cmp(i, op, v) | ClaimKind::NullOr(i, op, v) => range(*i, *op, *v),
        ClaimKind::OneOf { col, values, .. } if rel.cols[*col].ty != Type::Float => values::narrow(&mut f.cols[*col].domain, values, &deps),
        ClaimKind::NotNull(_) | ClaimKind::OneOf { .. } | ClaimKind::Implies(..) | ClaimKind::Row(_) => {}
    }
    if let ClaimKind::NotNull(i) | ClaimKind::Cmp(i, ..) | ClaimKind::OneOf { col: i, null: false, .. } = kind {
        f.cols[*i].not_null = better(f.cols[*i].not_null.take(), Some(deps.clone()));
    }
    if let Some(e) = kind.row_condition() {
        f.rows.push((kind.when().cloned(), e, deps));
    }
}

fn source_facts(rel: &Rel, grain: &Option<Vec<usize>>, not_null: &[bool], checks: &[Expr]) -> Facts {
    let mut f = Facts {
        stable: Some(Deps::new()),
        rows: vec![],
        grains: grain.iter().map(|g| (g.clone(), Deps::new())).collect(),
        cols: not_null
            .iter()
            .map(|n| ColFacts {
                not_null: n.then(Deps::new),
                domain: None,
                range: Range::any(),
                totals: vec![],
            })
            .collect(),
    };
    // check は「偽でない」ことの保証。`and` で分けた各条件も偽でないので、NULL でない値については真になる
    for e in checks.iter().flat_map(|c| c.conjuncts()) {
        if let Some((Expr::Col(_, c), v)) = values::listed(e) {
            values::narrow(&mut f.cols[*c].domain, &v, &Deps::new());
        }
        let int = |c: usize| rel.cols[c].ty == Type::Int;
        match e {
            Expr::IsNull(x, true) => {
                if let Expr::Col(_, c) = **x {
                    f.cols[c].not_null = Some(Deps::new());
                }
            }
            Expr::Bin(op, a, b) if op.is_comparison() => match (&**a, &**b) {
                (Expr::Col(_, c), Expr::Num { value, .. }) => f.cols[*c].range.meet(&Range::from_cmp(*op, *value, int(*c))),
                (Expr::Num { value, .. }, Expr::Col(_, c)) => f.cols[*c].range.meet(&Range::from_cmp(op.flip(), *value, int(*c))),
                _ => {}
            },
            Expr::Between(x, a, b, false) => {
                if let (Expr::Col(_, c), Expr::Num { value: lo, .. }, Expr::Num { value: hi, .. }) = (&**x, &**a, &**b) {
                    f.cols[*c].range.meet(&Range::from_cmp(BinOp::Ge, *lo, int(*c)));
                    f.cols[*c].range.meet(&Range::from_cmp(BinOp::Le, *hi, int(*c)));
                }
            }
            _ => {}
        }
    }
    f
}

/// 証明できる grain のうち、余分な列を含まないもの（3列まで）
pub fn grain_candidates(p: &Program, proof: &Proof, r: RelId) -> Vec<Vec<usize>> {
    let union = union::Union::new(p, r, &proof.facts, None, Fault::None);
    let prover = p.rels[r].query().map(|q| Prover::new(p, q, &proof.facts, None, Fault::None));
    let proven = |cols: &[usize]| match (&union, &prover) {
        (Some(u), _) => u.grain(cols).is_ok(),
        (_, Some(p)) => p.grain(cols).is_some(),
        _ => false,
    };
    let n = p.rels[r].cols.len();
    let mut found: Vec<Vec<usize>> = vec![];
    let mut level: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    for _ in 0..3 {
        let mut next = vec![];
        for s in level {
            if found.iter().any(|f| f.iter().all(|i| s.contains(i))) {
                continue;
            }
            if proven(&s) {
                found.push(s);
            } else {
                next.extend((s.last().unwrap() + 1..n).map(|i| [s.clone(), vec![i]].concat()));
            }
            if found.len() + next.len() > 2000 {
                return found;
            }
        }
        level = next;
    }
    found
}
