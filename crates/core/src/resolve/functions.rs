//! Definitions of functions. Each is checked once on its own, and expanded where it is called.

use super::*;

/// A function whose definition has been checked
pub(super) struct Def {
    /// An index into `Program::functions`
    pub(super) index: usize,
    pub(super) params: Vec<(String, Type)>,
    pub(super) body: ast::Expr,
}

pub(super) struct Fns<'a> {
    pub(super) paths: Paths<'a>,
    /// By the full name
    pub(super) defs: HashMap<String, Def>,
    pub(super) calls: RefCell<Vec<(Span, usize)>>,
}

/// Whether a value of this type can be a parameter or result of type `to`
pub(super) fn assignable(from: Type, to: Type) -> bool {
    let rank = |t| match t {
        Type::Int => 0,
        Type::Decimal => 1,
        _ => 2,
    };
    from == to || (from.is_numeric() && to.is_numeric() && rank(from) <= rank(to))
}

/// The names of the called functions
pub(super) fn called<'e>(e: &'e ast::Expr, out: &mut Vec<&'e ast::Ident>) {
    if let ExprKind::Call { name, .. } = &e.kind {
        out.push(name);
    }
    e.children().into_iter().for_each(|x| called(x, out));
}

impl Builder<'_> {
    /// Checks all functions, starting with those that are called by others
    pub(super) fn functions(&mut self) {
        for i in 0..self.items.len() {
            self.function_after_callees(i);
        }
        // Clear the marks of the cycle detection before checking table references
        let items = self.items;
        for (s, it) in self.state.iter_mut().zip(items) {
            *s = if matches!(it, Item::Function(_)) {
                State::Failed
            } else {
                State::New
            };
        }
    }

    pub(super) fn function_after_callees(&mut self, i: usize) {
        let items = self.items;
        let Item::Function(f) = &items[i] else { return };
        if self.state[i] != State::New {
            return;
        }
        if self.path.len() > MAX_DEPTH {
            self.errors
                .push(Diagnostic::new(f.name.span, "function calls are nested too deeply"));
            self.state[i] = State::Failed;
            return;
        }
        self.state[i] = State::Visiting;
        self.path.push(i);
        let mut callees = vec![];
        called(&f.body, &mut callees);
        for c in &f.contract.claims {
            c.when.iter().chain([&c.expr]).for_each(|e| called(e, &mut callees));
        }
        let mut ok = true;
        for n in callees {
            let Some(&j) = self.fns.paths.full(n).ok().and_then(|k| self.names.get(&k)) else {
                continue;
            };
            if self.state[j] == State::Visiting {
                let from = self.path.iter().position(|p| *p == j).unwrap();
                let mut names: Vec<_> = self.path[from..].iter().map(|p| self.keys[*p].as_str()).collect();
                names.push(&self.keys[j]);
                self.errors.push(Diagnostic::new(
                    n.span,
                    format!("recursive functions are not supported: {}", names.join(" → ")),
                ));
                ok = false;
                continue;
            }
            self.function_after_callees(j);
            // If a called function failed, do not report another error with the same cause
            ok &= self.state[j] != State::Failed;
        }
        self.path.pop();
        let result = if ok {
            self.function(f, &self.keys[i]).map_err(Some)
        } else {
            Err(None)
        };
        self.state[i] = match result {
            Ok(()) => State::Done(0),
            Err(e) => {
                self.errors.extend(e.flatten());
                State::Failed
            }
        };
    }

    pub(super) fn function(&mut self, f: &ast::Function, key: &str) -> std::result::Result<(), Option<Diagnostic>> {
        let mut params: Vec<Col> = vec![];
        for (n, ty) in &f.params {
            if n.name == "result" {
                return Err(Some(Diagnostic::new(
                    n.span,
                    "`result` means the result of the function, so it cannot be a parameter name",
                )));
            }
            if params.iter().any(|p| p.name == n.name) {
                return Err(Some(Diagnostic::new(n.span, format!("parameter `{}` is declared twice", n.name))));
            }
            params.push(Col {
                name: n.name.clone(),
                ty: *ty,
            });
        }
        if BUILT_IN.contains(&f.name.name.as_str()) || WINDOWS.contains(&f.name.name.as_str()) {
            return Err(Some(Diagnostic::new(
                f.name.span,
                format!("`{}` is the name of a built-in function", f.name.name),
            )));
        }
        if let Some(g) = &f.contract.grain {
            return Err(Some(Diagnostic::new(
                g.span,
                "a function returns one value, so it cannot have a grain",
            )));
        }
        for c in &f.contract.claims {
            if c.tested.is_some() {
                return Err(Some(Diagnostic::new(c.span, "a function contract cannot be `tested`").note(
                    "if it cannot be proven, write it with `tested` in the contracts of the model that uses the function",
                )));
            }
            if let Some(t) = &c.all {
                return Err(Some(Diagnostic::new(t.span, "a function contract cannot use `all`")));
            }
            no_agg(&c.expr, "a function contract")?;
        }
        no_agg(&f.body, "a function")?;
        let scope = Scope {
            tables: vec![(String::new(), &params)],
            fns: &self.fns,
            args: None,
            merged: vec![],
            either: vec![],
            unnamed: None,
            windows: false,
            given: Given::none(),
        };
        let (body, ty) = scope.typed(&f.body)?;
        check_size(&body, f.body.span)?;
        if !assignable(ty, f.returns) {
            return Err(Some(Diagnostic::new(
                f.returns_span,
                format!(
                    "the result type is declared as {}, but the calculation returns {}",
                    f.returns.name(),
                    ty.name()
                ),
            )));
        }
        let mut cols = vec![Col { name: "result".into(), ty }];
        cols.extend(params.iter().cloned());
        if let Some((c, x)) = f.contract.claims.iter().find_map(|c| Some((c, c.references.as_ref()?))) {
            let word = if c.covers { "covers" } else { "references" };
            return Err(Some(Diagnostic::new(x.span, format!("a function contract cannot use `{word}`"))));
        }
        let claims = self.contract(&f.contract, &cols, &[]).map_err(|e| {
            e.map(|mut d| {
                d.notes.retain(|n| !n.contains("tested"));
                d
            })
        })?;
        let span = f.name.span;
        let input = Rel {
            name: "a parameter".into(),
            span,
            cols: params.clone(),
            kind: RelKind::Source {
                table: vec![],
                csv: None,
                grain: None,
                not_null: vec![false; params.len()],
                checks: vec![],
                references: vec![None; params.len()],
                digits: vec![None; params.len()],
            },
            claims: vec![],
            docs: Docs::default(),
        };
        let docs = docs(&f.contract.descriptions, &cols)?;
        let query = Query {
            distinct: false,
            items: std::iter::once(body).chain((0..params.len()).map(|c| Expr::Col(0, c))).collect(),
            tables: vec![Table {
                rel: 0,
                alias: String::new(),
                span,
                join: None,
                on: None,
                not_in: None,
            }],
            where_: None,
            group_by: vec![],
            having: None,
            qualify: None,
        };
        let output = Rel {
            name: key.into(),
            span,
            cols,
            kind: RelKind::Model {
                ctes: vec![],
                body: Body::Select(Box::new(query)),
                materialized: false,
                explicit: false,
            },
            claims,
            docs,
        };
        self.fns.defs.insert(
            key.into(),
            Def {
                index: self.program.functions.len(),
                params: params.iter().map(|p| (p.name.clone(), p.ty)).collect(),
                body: f.body.clone(),
            },
        );
        self.program.functions.push(Function {
            name: key.into(),
            span,
            params,
            returns: f.returns,
            program: Program {
                rels: vec![input, output],
                is_function: true,
                ..Program::default()
            },
        });
        Ok(())
    }
}
