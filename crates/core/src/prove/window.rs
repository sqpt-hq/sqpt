//! `row_number()` からわかること。
//!
//! 番号は PARTITION BY の組の中で重ならない。だから、組のキーと番号から行が1つに決まる。
//! 並び順が同点の行には、どちらの番号が付くか決まっていない。そのような表の結果は、実行のたびに変わりうる。

use super::*;

/// 並び順が同点になりうる `row_number()`
#[derive(Debug, Clone, PartialEq)]
pub struct Tie {
    pub rel: RelId,
    pub column: usize,
    /// 並び順に加えれば、順序が1つに決まる列。(クエリの中の表の番号, 列番号)
    pub add: Vec<(usize, usize)>,
}

impl Prover<'_> {
    pub(super) fn window_fds(&self, fds: &mut Vec<Fd>) {
        for (i, e) in self.q.items.iter().enumerate() {
            let Expr::RowNumber { partition, .. } = e else { continue };
            let mut from = vec![Attr::Out(i)];
            if self.fault != Fault::RowNumberIgnoresPartition {
                from.extend((0..partition.len()).map(|k| Attr::Part(i, k)));
            }
            for (k, x) in partition.iter().enumerate() {
                if let Some(o) = self.q.items.iter().position(|y| x == y) {
                    fds.push(Fd {
                        from: vec![Attr::Out(o)],
                        to: Attr::Part(i, k),
                        deps: Deps::new(),
                    });
                }
            }
            fds.extend((0..self.q.tables.len()).map(|t| Fd {
                from: from.clone(),
                to: Attr::Row(t),
                deps: Deps::new(),
            }));
        }
    }

    /// 組のキーがすべて出力にあれば、それと番号の組は grain になる
    pub(super) fn window_grains(&self) -> Vec<(Vec<usize>, Deps)> {
        let items = &self.q.items;
        let grain = |(i, e): (usize, &Expr)| {
            let Expr::RowNumber { partition, .. } = e else { return None };
            let mut cols: Vec<usize> = partition.iter().map(|x| items.iter().position(|y| x == y)).collect::<Option<_>>()?;
            cols.push(i);
            let deps = self.grain(&cols)?;
            Some((cols, deps))
        };
        items.iter().enumerate().filter_map(grain).collect()
    }

    /// これらの列から、すべての表の行が決まるか
    fn decides(&self, cols: impl Iterator<Item = (usize, usize)>) -> Option<Deps> {
        let c = closure(cols.map(|(t, c)| Attr::Col(t, c)), &self.fds);
        Prover::all(&c, (0..self.q.tables.len()).map(Attr::Row))
    }

    /// 組のキーと並び順のうち、列そのもの。計算した値は、違う行で同じ値になりうるので使わない
    fn sorted_by(e: &Expr) -> Vec<(usize, usize)> {
        let column = |x: &&Expr| if let Expr::Col(t, c) = x { Some((*t, *c)) } else { None };
        e.children().iter().filter_map(column).collect()
    }

    pub(super) fn stable(&self) -> Option<Deps> {
        let mut deps = Deps::new();
        for f in &self.facts {
            deps.extend(f.stable.as_ref()?);
        }
        for e in self.q.items.iter().filter(|e| matches!(e, Expr::RowNumber { .. })) {
            deps.extend(self.decides(Self::sorted_by(e).into_iter())?);
        }
        Some(deps)
    }

    pub(super) fn ties(&self, rel: RelId) -> Vec<Tie> {
        let mut out = vec![];
        for (column, e) in self.q.items.iter().enumerate() {
            let known = Self::sorted_by(e);
            let with = |add: &[(usize, usize)]| self.decides(known.iter().chain(add).copied()).is_some();
            // 同じ並び順は1回だけ知らせる
            if !matches!(e, Expr::RowNumber { .. }) || self.q.items[..column].contains(e) || with(&[]) {
                continue;
            }
            let grains = self.facts.iter().enumerate().filter_map(|(t, f)| Some((t, &f.grains.first()?.0)));
            let all = grains.flat_map(|(t, g)| g.iter().map(move |c| (t, *c))).collect();
            out.push(Tie {
                rel,
                column,
                add: explain::minimal(all, with).unwrap_or_default(),
            });
        }
        out
    }
}
