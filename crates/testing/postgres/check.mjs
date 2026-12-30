// `sqpt-testing export` の出力を読み、PostgreSQL（PGlite）で実行して期待値と照合する。
import { PGlite } from '@electric-sql/pglite'
import { createInterface } from 'node:readline'

const db = await PGlite.create()
await db.exec('create schema raw')

const same = (want, got) => {
  if (want === null || got === null) return want === got
  const [kind, v] = want
  // 数は、整数部と、末尾の0を除いた小数部で比べる
  if (kind === 'n') return v === (got.includes('.') ? got.replace(/\.?0+$/, '') : got)
  if (kind === 'f') return Math.abs(Number(v) - Number(got)) <= 1e-9 * Math.max(1, Math.abs(Number(v)))
  return v === got
}

const mismatch = (want, rows) => {
  if (want === true) return rows.length > 0 ? null : 'expected a violation, but got 0 rows'
  const rest = rows.map((r) => Object.values(r))
  for (const w of want) {
    const i = rest.findIndex((g) => w.every((x, k) => same(x, g[k])))
    if (i < 0) return `missing row: ${JSON.stringify(w)} (result: ${JSON.stringify(rows)})`
    rest.splice(i, 1)
  }
  return rest.length ? `extra rows: ${JSON.stringify(rest)}` : null
}

let [cases, queries, failures] = [0, 0, 0]
for await (const line of createInterface({ input: process.stdin })) {
  const c = JSON.parse(line)
  cases++
  let sql = c.setup
  try {
    // 前の件のモデルを消す。同じ名前でも、ビューとテーブルの間は置き換えられない
    await db.exec('rollback; drop schema public cascade; create schema public')
    await db.exec(sql)
    for (const d of c.data) {
      sql = d.insert
      await db.exec(sql)
      for (const [q, want] of d.queries) {
        sql = q
        queries++
        const problem = mismatch(want, (await db.query(q)).rows)
        if (problem) throw new Error(problem)
      }
    }
  } catch (e) {
    if (++failures <= 5) console.log(`[mismatch] ${e.message}\n${sql}\n${c.text}\n`)
  }
}
console.log(`PostgreSQL: generated programs: ${cases}, queries compared: ${queries}, problems: ${failures}`)
// 1件も読めていないときも失敗にする
process.exit(cases === 0 || failures ? 1 : 0)
