// Reads the output of `sqpt-testing export`, runs it on PostgreSQL (PGlite) and compares the results.
import { PGlite } from '@electric-sql/pglite'
import { createInterface } from 'node:readline'

const db = await PGlite.create()
await db.exec("create schema raw; set timezone = 'America/New_York'")

const same = (want, got) => {
  if (want === null || got === null) return want === got
  const [kind, v] = want
  // Compare numbers by the integer part and the fraction without trailing zeros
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

let [cases, queries, failures, divisions] = [0, 0, 0, 0]
for await (const line of createInterface({ input: process.stdin })) {
  const c = JSON.parse(line)
  cases++
  let sql = c.setup
  try {
    // Drop the models of the previous program. Even with the same name, a view cannot replace a table or the other way round
    await db.exec('rollback; drop schema public cascade; create schema public')
    await db.exec(sql)
    for (const d of c.data) {
      sql = d.insert
      await db.exec(sql)
      for (const [q, want] of d.queries) {
        sql = q
        queries++
        let rows
        try {
          rows = (await db.query(q)).rows
        } catch (e) {
          // PostgreSQL can divide before a condition removes the rows with 0. This is an error, not a silently wrong value
          if (e.message !== 'division by zero') throw e
          divisions++
          continue
        }
        const problem = mismatch(want, rows)
        if (problem) throw new Error(problem)
      }
    }
  } catch (e) {
    // The same while a table is created. Then there is nothing to compare
    if (e.message === 'division by zero') divisions++
    else if (++failures <= 5) console.log(`[mismatch] ${e.message}\n${sql}\n${c.text}\n`)
  }
}
console.log(`PostgreSQL: generated programs: ${cases}, queries compared: ${queries}, divisions by zero: ${divisions}, problems: ${failures}`)
// Also fail if nothing was read
process.exit(cases === 0 || failures ? 1 : 0)
