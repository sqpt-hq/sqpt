//! What a FULL JOIN means, with simpler queries: the rows of a LEFT JOIN, and the rows of the other table without a match.
//!
//! Everything is proven for both, so a proof never has to deal with a FULL JOIN itself.

use crate::ir::*;
use sqpt_syntax::ast::{BinOp, JoinKind, Type};
use std::cell::Cell;

/// The two queries, if the rows of table `head` (0 or 1) come first
pub struct Split {
    /// The first table is `head`, and the second the other one
    pub left: Query,
    /// The first table is the other one. The columns of `head` are NULL
    pub rest: Query,
    /// What each condition in ON compares: a value of the first table of `left`, and one of the first table of `rest`. None if equal values
    /// could still look different, as with floating point
    pub keys: Option<Vec<(Expr, Expr)>>,
}

type Types<'a> = &'a dyn Fn(usize, usize) -> Type;

fn uses(e: &Expr, table: usize) -> bool {
    let c = e.columns();
    !c.is_empty() && c.iter().all(|(t, _)| *t == table)
}

/// The two sides of a condition that a FULL JOIN can have in ON: a value of the first table and one of the second
pub fn sides(e: &Expr) -> Option<(&Expr, &Expr)> {
    match e {
        Expr::Bin(BinOp::Eq, a, b) if uses(a, 0) && uses(b, 1) => Some((a, b)),
        Expr::Bin(BinOp::Eq, a, b) if uses(a, 1) && uses(b, 0) => Some((b, a)),
        _ => None,
    }
}

fn moved(e: &Expr, to: &dyn Fn(usize) -> usize) -> Expr {
    e.replace(&|x| {
        if let Expr::Col(t, c) = x {
            Some(Expr::Col(to(*t), *c))
        } else {
            None
        }
    })
}

/// Calls `f` for the parts of `e`, but not for `e` itself
fn inside(e: &Expr, f: &dyn Fn(&Expr) -> Expr) -> Expr {
    let itself = Cell::new(true);
    e.replace(&|x| if itself.replace(false) { None } else { Some(f(x)) })
}

/// `coalesce(a.id, b.id)` is `a.id` in `a left join b on a.id = b.id`: with a match both are the same, and without one `b.id` is NULL
fn first_key(e: &Expr, keys: &[(Expr, Expr)]) -> Expr {
    let Expr::Coalesce(mut l) = inside(e, &|x| first_key(x, keys)) else {
        return inside(e, &|x| first_key(x, keys));
    };
    let same = |(a, b): &&(Expr, Expr)| l.len() > 1 && ((l[0] == *a && l[1] == *b) || (l[0] == *b && l[1] == *a));
    if let Some((a, _)) = keys.iter().find(same) {
        l.splice(..2, [a.clone()]);
    }
    if l.len() == 1 { l.remove(0) } else { Expr::Coalesce(l) }
}

/// The value of `e` in a row where all columns of `table` are NULL
fn without(e: &Expr, table: usize, ty: Types) -> Expr {
    if matches!(e, Expr::Col(t, _) if *t == table) {
        return Expr::Null;
    }
    let new = simplify(inside(e, &|x| without(x, table, ty)));
    // `coalesce(a.price, b.count)` still has the type of both
    match (new.ty(&ty), e.ty(&ty)) {
        (Some(from), Some(to)) if from != to => Expr::Cast {
            x: Box::new(new),
            from,
            to,
            strict: Strict(None),
        },
        _ => new,
    }
}

fn simplify(e: Expr) -> Expr {
    let null = |x: &Expr| *x == Expr::Null;
    let first = |mut l: Vec<Expr>, all: &dyn Fn(Vec<Expr>) -> Expr| {
        l.retain(|x| !null(x));
        match l.len() {
            0 => Expr::Null,
            1 => l.remove(0),
            _ => all(l),
        }
    };
    match e {
        Expr::Coalesce(l) => first(l, &Expr::Coalesce),
        Expr::Func(f @ (Func::Greatest | Func::Least), l) => first(l, &|l| Expr::Func(f, l)),
        Expr::IsNull(x, negated) if null(&x) => Expr::Bool(!negated),
        Expr::Bin(op @ (BinOp::And | BinOp::Or), a, b) => {
            // The value that decides the result, and the one that changes nothing
            let (decides, neutral) = (Expr::Bool(op == BinOp::Or), Expr::Bool(op == BinOp::And));
            match () {
                _ if *a == decides || *b == decides => decides,
                _ if *a == neutral => *b,
                _ if *b == neutral => *a,
                _ if null(&a) && null(&b) => Expr::Null,
                _ => Expr::Bin(op, a, b),
            }
        }
        Expr::Not(x) => match *x {
            Expr::Bool(b) => Expr::Bool(!b),
            Expr::Null => Expr::Null,
            x => Expr::Not(Box::new(x)),
        },
        Expr::Case(whens, mut els) => {
            let mut kept = vec![];
            for (when, then) in whens {
                match when {
                    Expr::Null | Expr::Bool(false) => {}
                    Expr::Bool(true) => {
                        els = Some(Box::new(then));
                        break;
                    }
                    _ => kept.push((when, then)),
                }
            }
            if kept.is_empty() {
                els.map_or(Expr::Null, |x| *x)
            } else {
                Expr::Case(kept, els)
            }
        }
        // The other values can still decide the result
        Expr::In(ref x, ..) | Expr::Between(ref x, ..) if !null(x) => e,
        e if !matches!(e, Expr::Agg(..) | Expr::StringAgg(_) | Expr::Window(_)) && e.children().into_iter().any(null) => Expr::Null,
        e => e,
    }
}

fn condition(e: Option<Expr>) -> Option<Expr> {
    match e {
        // Neither keeps a row
        Some(Expr::Null) => Some(Expr::Bool(false)),
        Some(Expr::Bool(true)) => None,
        e => e,
    }
}

/// `written` has a FULL JOIN as its first join
pub fn split(written: &Query, head: usize, types: Types) -> Split {
    let on = written.tables[1].on.as_ref().expect("checked when resolving");
    let other = 1 - head;
    let pairs: Vec<(&Expr, &Expr)> = on
        .conjuncts()
        .into_iter()
        .map(|e| sides(e).expect("checked when resolving"))
        .map(|(a, b)| if head == 0 { (a, b) } else { (b, a) })
        .collect();
    let exact = |(a, b): &(&Expr, &Expr)| a.ty(&types) == b.ty(&types) && a.ty(&types) != Some(Type::Float);

    let to_left = |t: usize| match t {
        t if t == head => 0,
        t if t == other => 1,
        t => t,
    };
    let same: Vec<_> = pairs
        .iter()
        .filter(|p| exact(p))
        .map(|(a, b)| (moved(a, &to_left), moved(b, &to_left)))
        .collect();
    let mut left = written.clone();
    left.exprs_mut().for_each(|e| *e = moved(e, &to_left));
    let on = left.tables[1].on.clone();
    left.exprs_mut().for_each(|e| *e = first_key(e, &same));
    left.tables.swap(0, head);
    left.tables[0].join = None;
    left.tables[0].on = None;
    left.tables[1].join = Some(JoinKind::Left);
    left.tables[1].on = on;

    // The table without a match becomes the first `not exists`, so the positions of the others stay the same
    let joined = written.tables.iter().take_while(|t| !t.is_test()).count();
    let to_rest = |t: usize| match t {
        t if t == head => joined - 1,
        t if t == other => 0,
        t if t < joined => t - 1,
        t => t,
    };
    let mut rest = written.clone();
    let on = moved(rest.tables[1].on.as_ref().expect("the same"), &to_rest);
    rest.tables[1].on = None;
    rest.exprs_mut().for_each(|e| *e = moved(&without(e, head, types), &to_rest));
    rest.where_ = condition(rest.where_);
    let mut gone = rest.tables.remove(head);
    rest.tables[0].join = None;
    for t in &mut rest.tables {
        if t.on == Some(Expr::Null) {
            t.on = Some(Expr::Bool(false));
        }
    }
    gone.join = Some(JoinKind::NotExists);
    gone.on = Some(on);
    rest.tables.insert(joined - 1, gone);

    Split {
        left,
        rest,
        keys: pairs
            .iter()
            .all(exact)
            .then(|| pairs.iter().map(|(a, b)| (moved(a, &to_left), moved(b, &to_rest))).collect()),
    }
}
