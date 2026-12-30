//! 証明の結果を表示する。

use crate::render;
use ensuresql_core::dialect::{self, Dialect};
use ensuresql_core::ir::*;
use ensuresql_core::prove::{Outcome, Proof, grain_candidates, prove_for};
use ensuresql_core::search::{Counterexample, counterexample};
use ensuresql_syntax::{Diagnostic, SourceFile};

#[derive(Default)]
pub struct Summary {
    pub proven: usize,
    pub conditional: usize,
    pub tested: usize,
    pub unproven: usize,
}

fn candidates_note(p: &Program, r: RelId, candidates: &[Vec<usize>]) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let names = |c: &Vec<usize>| {
        format!(
            "grain {}",
            c.iter().map(|i| p.rels[r].cols[*i].name.as_str()).collect::<Vec<_>>().join(", ")
        )
    };
    Some(format!(
        "証明できる候補: {}",
        candidates.iter().take(5).map(names).collect::<Vec<_>>().join(" / ")
    ))
}

fn kind_name(p: &Program, r: RelId) -> &'static str {
    match p.rels[r].kind {
        RelKind::Cte { .. } => "CTE",
        RelKind::Model { .. } => "model",
        RelKind::Source { .. } => "source",
    }
}

pub fn missing_grain(p: &Program, r: RelId, candidates: &[Vec<usize>]) -> Diagnostic {
    let rel = &p.rels[r];
    Diagnostic::new(
        rel.span,
        format!(
            "{} `{}` に grain がありません。1行が何を表すかを書いてください",
            kind_name(p, r),
            rel.name
        ),
    )
    .note(candidates_note(p, r, candidates).unwrap_or("証明できる候補は見つかりませんでした".into()))
}

/// CTE は `モデル.CTE` の形で表示する
fn full_name(p: &Program, r: RelId) -> String {
    let owner = p
        .rels
        .iter()
        .find(|m| matches!(&m.kind, RelKind::Model { ctes, .. } if ctes.contains(&r)));
    owner.map_or(String::new(), |m| format!("{}.", m.name)) + &p.rels[r].name
}

fn is_unproven(o: &Outcome) -> bool {
    matches!(o, Outcome::Unproven(_))
}

/// 積を丸める方言だけで証明できない契約の説明
fn rounding_note(d: &dyn Dialect) -> String {
    format!(
        "積に誤差のない方言（duckdb など）では証明できます。{} では decimal 同士の積が小数{}桁までに丸められることがあり、証明できません",
        d.name(),
        d.product_scale().unwrap_or_default()
    )
}

/// 方言ごとの違いを表示する。(未証明があるか, エラーがあるか) を返す
pub fn compare(p: &Program, exact: &Proof, dialects: &[&'static dyn Dialect], schema: Option<&str>, files: &[SourceFile]) -> (bool, bool) {
    let (mut unproven, mut failed) = (false, false);
    let mut rows = vec![];
    let mut details = vec![];
    for d in dialects {
        let errors = dialect::check(p, *d, schema);
        let warnings = dialect::warnings(p, *d);
        let proof = prove_for(p, d.product_scale());
        let mut only_here = 0;
        for (r, rel) in p.rels.iter().enumerate() {
            for ((c, here), base) in rel.claims.iter().zip(&proof.outcomes[r]).zip(&exact.outcomes[r]) {
                unproven |= is_unproven(here);
                if let Outcome::Unproven(why) = here
                    && !is_unproven(base)
                {
                    only_here += 1;
                    let mut diagnostic = Diagnostic::new(
                        c.span,
                        format!(
                            "{} では、`{}` の契約 `{}` を証明できません",
                            d.name(),
                            full_name(p, r),
                            p.claim_text(r, c)
                        ),
                    );
                    diagnostic.notes = why.iter().map(|w| format!("理由: {w}")).chain([rounding_note(*d)]).collect();
                    details.push(render::diagnostic("未証明", files, &diagnostic));
                }
            }
        }
        failed |= !errors.is_empty();
        rows.push(vec![
            d.name().to_string(),
            errors.len().to_string(),
            only_here.to_string(),
            warnings.len().to_string(),
            if d.verified() { "済み" } else { "まだ" }.to_string(),
        ]);
        details.extend(errors.iter().map(|e| render::diagnostic("エラー", files, e)));
        details.extend(warnings.iter().map(|w| render::diagnostic("警告", files, w)));
    }
    println!("\n方言ごとの違い");
    let header = [
        "方言",
        "エラー",
        "この方言でだけ未証明",
        "値が変わりうる箇所",
        "実際のデータベースでの検証",
    ];
    println!("{}\n", render::table(&header, &rows));
    details.iter().for_each(|d| eprintln!("{d}"));
    (unproven, failed)
}

/// `proof` はこの方言での証明、`exact` は積に誤差がないときの証明
pub fn print(p: &Program, proof: &Proof, exact: &Proof, d: &dyn Dialect, files: &[SourceFile]) -> Summary {
    let mut s = Summary::default();
    let name = |r: RelId| full_name(p, r);
    let mut failures = vec![];
    for (r, rel) in p.rels.iter().enumerate() {
        if rel.query().is_none() {
            continue;
        }
        println!("{} {}", kind_name(p, r), name(r));
        for (n, (c, o)) in rel.claims.iter().zip(&proof.outcomes[r]).enumerate() {
            let text = p.claim_text(r, c);
            match o {
                Outcome::Proven(d) if d.is_empty() => {
                    s.proven += 1;
                    println!("  証明済み    {text}");
                }
                Outcome::Proven(deps) => {
                    s.conditional += 1;
                    println!("  条件付き    {text}");
                    for (t, m) in deps {
                        println!(
                            "              次のテストが通る場合だけ成り立つ: {}: {}",
                            name(*t),
                            p.claim_text(*t, &p.rels[*t].claims[*m])
                        );
                    }
                }
                Outcome::Tested => {
                    s.tested += 1;
                    println!("  テスト      {text}");
                }
                Outcome::Unproven(why) => {
                    s.unproven += 1;
                    println!("  未証明      {text}");
                    failures.push((r, c, why, !is_unproven(&exact.outcomes[r][n])));
                }
            }
        }
    }
    println!();
    for (r, c, why, rounding) in failures {
        let mut why: Vec<String> = why.iter().map(|w| format!("理由: {w}")).collect();
        if rounding {
            why.push(rounding_note(d));
        }
        eprintln!("{}", failure(p, proof, files, r, c, why));
    }
    for gap in &proof.gaps {
        let place = match gap.column {
            Some(c) => format!("の列 `{}` ", p.rels[gap.rel].cols[c].name),
            None => String::new(),
        };
        let mut d = Diagnostic::new(
            p.rels[gap.rel].span,
            format!(
                "`{}` {place}の case に漏れがあります。その行の結果は NULL になります",
                full_name(p, gap.rel)
            ),
        );
        d.notes = gap.notes.clone();
        d.notes.push("意図したものなら、`else null` と書けばこの警告は出ません".into());
        eprintln!("{}", render::diagnostic("警告", files, &d));
    }
    println!(
        "証明済み {} 件、条件付きの証明 {} 件、テストに回した契約 {} 件、未証明 {} 件",
        s.proven, s.conditional, s.tested, s.unproven
    );
    s
}

fn failure(p: &Program, proof: &Proof, files: &[SourceFile], r: RelId, c: &Claim, mut notes: Vec<String>) -> String {
    let text = p.claim_text(r, c);
    if matches!(c.kind, ClaimKind::Grain(_)) {
        notes.extend(candidates_note(p, r, &grain_candidates(p, proof, r)));
    }
    let found = counterexample(p, r, &c.kind);
    let message = if found.is_some() {
        format!("契約 `{text}` は誤りです（反例あり）")
    } else {
        notes.push("反例は見つかりませんでした。正しいかもしれませんが、証明できません".into());
        let upstream = p
            .upstream(r)
            .into_iter()
            .filter(|u| *u != r)
            .any(|u| proof.outcomes[u].iter().any(|o| matches!(o, Outcome::Unproven(_))));
        if upstream {
            notes.push("上流に未証明の契約があります。未証明の契約は前提に使えないので、先に上流を直してください".into());
        }
        notes.push("証明できない理由がわかっているなら、`tested ... because '理由'` で実行時テストに回せます".into());
        format!("契約 `{text}` を証明できません")
    };
    let mut s = render::diagnostic(
        if found.is_some() { "誤り" } else { "未証明" },
        files,
        &Diagnostic {
            span: c.span,
            message,
            notes,
        },
    );
    if let Some(ce) = found {
        s += &example(p, r, c, &ce);
    }
    s
}

fn example(p: &Program, r: RelId, c: &Claim, ce: &Counterexample) -> String {
    let show = |r: RelId, rows: &[Vec<ensuresql_core::eval::Value>]| {
        let h: Vec<&str> = p.rels[r].cols.iter().map(|c| c.name.as_str()).collect();
        let rows: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|v| v.to_string()).collect()).collect();
        render::table(&h, &rows)
    };
    let mut s = String::from("  契約が破れるデータの例:\n");
    for (t, rows) in &ce.sources {
        s += &format!("\n  {}\n{}\n", p.rels[*t].name, show(*t, rows));
    }
    s += &format!("\n  → {} の結果\n{}\n", p.rels[r].name, show(r, &ce.output));
    if let ClaimKind::SumEq(i, t, j) = c.kind
        && let Some((actual, expected)) = &ce.sums
    {
        s += &format!(
            "\n  sum({}) は {actual}、sum({}.{}) は {expected} で、一致しません\n",
            p.rels[r].cols[i].name, p.rels[t].name, p.rels[t].cols[j].name
        );
    }
    s
}
