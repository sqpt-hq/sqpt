# ensuresql（仮の名前）

契約を証明できたときだけ SQL を出力するコンパイラ。
SQL の前に「何が必ず成り立つか」を書くと、データベースに接続せず、データも見ずに確かめる。
証明できなければコンパイルエラーになり、SQL は1つも出力しない。

## 使い方

```sh
cargo run -- check examples/ok       # 契約を証明する
cargo run -- build examples/ok       # 証明できたら ensuresql-out に SQL を出力する
cargo run -- check examples/fanout   # 失敗する例。原因と、契約が破れるデータを表示する
```

出力先には2種類の SQL ができる。

- `models/`: ビューを作る SQL。番号順に実行する
- `tests/`: source の宣言と `tested` の契約を確かめる SQL。0行なら合格

証明は、source の宣言が実際のデータと合っていることを前提にしている。`tests/` を実行して確かめる。

## 契約の意味

契約の条件は「値があり、条件を満たす」という意味になる。NULL は「未設定」であり、`0` とは区別する。

| 契約 | NULL の行 |
|---|---|
| `ensures total >= 0` | 違反 |
| `ensures total is null or total >= 0` | 合格（未設定を許す） |
| `ensures status = 'cancelled' implies amount = 0` | `amount` が NULL なら違反。`status` が NULL の行は対象外 |

source の `check` だけは、データベースの CHECK 制約と同じ意味になる（NULL は合格）。

`implies` は、`case` と `coalesce` の分岐をたどって証明する。

`ensures label in ('有効', '取消')` は、とりうる値がこの中に限られることを証明する。候補は、source の `check (status in (...))`、整数の範囲、上流の契約から求める。

### `case` の漏れ

`else` のない `case` で、どの条件にも当てはまらない行がありうるときは、契約がなくても警告する（終了コードは変わらない）。わざと NULL にするときは `else null` と書く。`else 'その他'` のように受け皿があるものは、漏れとはみなさない。

例: `cargo run -- check examples/status`

## SQL の方言

`--dialect` で出力先を選ぶ（省略時は `duckdb`）。
```sh
cargo run -- build --dialect postgres --schema marts examples/ok
cargo run -- check --dialect all examples/tax   # 方言を変えると何が変わるかを比べる
```

| 方言 | 実際に動かした検証 | 注意 |
|---|---|---|
| `duckdb` | 済み（2.0.1） | |
| `postgres` | 済み（PGlite、PostgreSQL 19） | 列の構成や型を変えたビューは、先に手で削除する。`create or replace view` では置き換えられず、エラーになって古いビューが残る |
| `bigquery` | **まだ** | `--schema データセット` が必須。decimal 同士の積が丸められることがある |
| `snowflake` | **まだ** | decimal 同士の積が丸められることがある |

方言による違いは、次のどれかになる。気づかないまま意味が変わることはないようにする。

- **変換する**: 同じ意味に書き換えられるもの。PostgreSQL の整数同士の割り算など
- **証明に反映する**: decimal 同士の積の丸めなど。丸めを考えても成り立つ契約だけを証明済みとし、値が変わりうる列は警告する
- **エラーにする**: 表せない桁数の定数など

方言を増やすには、`crates/core/src/dialect.rs` の `Dialect` を実装して `ALL` に加える。
アダプタの役割は表記の変換だけではない。割り算が切り捨てられないことなど、証明器が前提にしている意味を再現する。
再現できない違いは、証明に反映するか、エラーにする。

## テスト

```sh
cargo test                                                      # 規則と CLI のテスト
cargo run --release -p ensuresql-testing -- random 10000        # ランダム試験
cargo run --release -p ensuresql-testing -- faults              # 壊す試験

# PostgreSQL との照合（Node.js が必要）
npm install --ignore-scripts --prefix crates/testing/postgres
cargo run --release -p ensuresql-testing -- export 1000 | node crates/testing/postgres/check.mjs
```

`ensuresql-testing` は DuckDB をソースからビルドするので、初回は5分ほどかかる。
証明器の規則を変えたら、ランダム試験と壊す試験を両方実行する。

DuckDB 2.0.1 には、最適化によって正しい行が消えることがある。
再現する例は [docs/duckdb-sum-statistics.sql](docs/duckdb-sum-statistics.sql) にあり、ランダム試験ではこの最適化を切っている。

`common_subplan` の最適化でも、集計した表を2回結合すると、値が黙って変わることがある。再現する例は [docs/duckdb-common-subplan.sql](docs/duckdb-common-subplan.sql) にあり、これも試験では切っている。

## 構成

| クレート | 役割 |
|---|---|
| `crates/syntax` | 字句解析、構文解析、位置情報付きの構文木 |
| `crates/core` | 名前解決、型検査、証明器、反例探索、SQL 出力 |
| `crates/cli` | `check` / `build` とエラー表示 |
| `crates/testing` | ランダム試験と壊す試験 |
