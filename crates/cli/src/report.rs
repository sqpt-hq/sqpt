//! 証明の結果を表示する。

use crate::render;
use ensuresql_core::ir::*;
use ensuresql_core::prove::{Outcome, Proof, grain_candidates};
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

pub fn print(p: &Program, proof: &Proof, files: &[SourceFile]) -> Summary {
    let mut s = Summary::default();
    let mut owner: Vec<Option<RelId>> = vec![None; p.rels.len()];
    for (m, rel) in p.rels.iter().enumerate() {
        if let RelKind::Model { ctes, .. } = &rel.kind {
            ctes.iter().for_each(|c| owner[*c] = Some(m));
        }
    }
    let name = |r: RelId| match owner[r] {
        Some(m) => format!("{}.{}", p.rels[m].name, p.rels[r].name),
        None => p.rels[r].name.clone(),
    };
    let mut failures = vec![];
    for (r, rel) in p.rels.iter().enumerate() {
        if rel.query().is_none() {
            continue;
        }
        println!("{} {}", kind_name(p, r), name(r));
        for (c, o) in rel.claims.iter().zip(&proof.outcomes[r]) {
            let text = p.claim_text(r, c);
            match o {
                Outcome::Proven(d) if d.is_empty() => {
                    s.proven += 1;
                    println!("  証明済み    {text}");
                }
                Outcome::Proven(d) => {
                    s.conditional += 1;
                    println!("  条件付き    {text}");
                    for (t, n) in d {
                        println!(
                            "              次のテストが通る場合だけ成り立つ: {}: {}",
                            name(*t),
                            p.claim_text(*t, &p.rels[*t].claims[*n])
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
                    failures.push((r, c, why));
                }
            }
        }
    }
    println!();
    for (r, c, why) in failures {
        eprintln!("{}", failure(p, proof, files, r, c, why));
    }
    println!(
        "証明済み {} 件、条件付きの証明 {} 件、テストに回した契約 {} 件、未証明 {} 件",
        s.proven, s.conditional, s.tested, s.unproven
    );
    s
}

fn failure(p: &Program, proof: &Proof, files: &[SourceFile], r: RelId, c: &Claim, why: &[String]) -> String {
    let text = p.claim_text(r, c);
    let mut notes: Vec<String> = why.iter().map(|w| format!("理由: {w}")).collect();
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
